//! Local search reader: Qwen GGUF embeddings + in-process cosine index.
//!
//! Replaces the xerj sidecar as the default reader (registered PRD
//! deviation - see `SearchConfig`). The embedder is any OpenAI-compatible
//! `POST /v1/embeddings` endpoint; in practice `llama-server` running the
//! Qwen3-Embedding GGUF (see `launch/qwen-serve.sh`). Vectors live in
//! process and persist under `<workspace>/.haven/index/`:
//! - `meta.json`   {magic, version, dim, ids[], snippets[]}
//! - `vectors.bin` raw f32 rows, little endian (`dim * ids.len()` floats)
//!
//! Only the clean (pseudonymized) text is embedded and stored, so the
//! index itself cannot leak originals. Pushes run on a worker thread with
//! its own tokio runtime + reqwest client (same pattern as the sidecar
//! adapter) and never block ingest or annotation.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tracing::{info, warn};

use haven_common::config::SearchConfig;
use haven_common::error::{HavenError, Result};

const META_FILE: &str = "meta.json";
const VEC_FILE: &str = "vectors.bin";
const MAGIC: &str = "QIDX1";
const VERSION: u32 = 1;

pub struct QwenIndex {
    tx: Sender<(String, String)>,
    data: Arc<Mutex<IndexData>>,
}

#[derive(Clone, Default)]
struct IndexData {
    dim: usize,
    ids: Vec<String>,
    snippets: Vec<String>,
    vecs: Vec<Vec<f32>>,
}

impl QwenIndex {
    /// Open (or create) the persisted index and spawn the embed worker.
    pub fn open(dir: PathBuf, cfg: SearchConfig) -> Result<Self> {
        let loaded = load(&dir).unwrap_or_else(|e| {
            warn!(error = %e, "starting with an empty search index");
            IndexData::default()
        });
        info!(
            dir = %dir.display(),
            docs = loaded.ids.len(),
            "local qwen search index open"
        );
        let data = Arc::new(Mutex::new(loaded));
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_data = data.clone();
        let spawned = std::thread::Builder::new()
            .name("haven-qwen".into())
            .spawn(move || run_worker(dir, cfg, rx, worker_data));
        if let Err(e) = spawned {
            tracing::error!(error = %e, "failed to spawn qwen worker thread");
        }
        Ok(Self { tx, data })
    }

    /// Nearest documents for a query (cosine similarity over normalized
    /// vectors). The query is embedded on the caller's runtime; queries
    /// stay local and the audit stores only their length.
    pub async fn search(
        &self,
        http: &reqwest::Client,
        cfg: &SearchConfig,
        query: &str,
        k: usize,
    ) -> Result<Value> {
        let qtext = format!("{}{}", cfg.query_prefix, query);
        let mut qvec = embed_one(http, cfg, &qtext).await?;
        normalize(&mut qvec);
        let snapshot = super::orchestrator::lock(&self.data).clone();
        if snapshot.dim != 0 && snapshot.dim != qvec.len() {
            return Err(HavenError::Upstream(format!(
                "query dim {} != index dim {} (embedder model changed?)",
                qvec.len(),
                snapshot.dim
            )));
        }
        let mut scored: Vec<(f32, usize)> = snapshot
            .vecs
            .iter()
            .enumerate()
            .map(|(i, v)| (dot(&qvec, v), i))
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let hits: Vec<Value> = scored
            .into_iter()
            .take(k)
            .map(|(score, i)| {
                json!({
                    "doc_id": snapshot.ids[i],
                    "score": score,
                    "snippet": snapshot.snippets[i],
                })
            })
            .collect();
        Ok(json!({ "hits": hits }))
    }
}

impl super::reindexer::Reindexer for QwenIndex {
    fn reindex(&self, docs: &[(String, String)]) {
        for (doc_id, clean_text) in docs {
            if let Err(e) = self.tx.send((doc_id.clone(), clean_text.clone())) {
                warn!(error = %e, "qwen worker channel closed; dropping reindex request");
                break;
            }
        }
    }
}

fn run_worker(
    dir: PathBuf,
    cfg: SearchConfig,
    rx: Receiver<(String, String)>,
    data: Arc<Mutex<IndexData>>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(error = %e, "qwen worker runtime failed to start");
            return;
        }
    };
    // The client must be born on the runtime that will use it.
    let http = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(cfg.timeout_secs.max(1)))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "qwen worker http client failed to start");
            return;
        }
    };
    while let Ok(first) = rx.recv() {
        // Drain pending messages into one batched embeddings call.
        let mut batch: Vec<(String, String)> = vec![first];
        while batch.len() < 16 {
            match rx.try_recv() {
                Ok(more) => batch.push(more),
                Err(_) => break,
            }
        }
        let texts: Vec<String> = batch.iter().map(|(_, t)| t.clone()).collect();
        let vecs = match rt.block_on(async { embed(&http, &cfg, &texts).await }) {
            Ok(v) => v,
            Err(e) => {
                warn!(
                    error = %e,
                    count = batch.len(),
                    "qwen embed failed; skipped (delta reindex will refresh)"
                );
                continue;
            }
        };

        let dim = vecs.first().map(|v| v.len()).unwrap_or(0);
        let mut data = super::orchestrator::lock(&data);
        if data.dim != 0 && data.dim != dim {
            warn!(
                old = data.dim,
                new = dim,
                "embedder dimension changed; resetting the index"
            );
            *data = IndexData::default();
        }
        if data.dim == 0 {
            data.dim = dim;
        }
        for ((doc_id, text), mut vec) in batch.into_iter().zip(vecs) {
            normalize(&mut vec);
            let snip = snippet(&text, cfg.snippet_chars);
            match data.ids.iter().position(|id| id == &doc_id) {
                Some(i) => {
                    data.vecs[i] = vec;
                    data.snippets[i] = snip;
                }
                None => {
                    data.ids.push(doc_id);
                    data.snippets.push(snip);
                    data.vecs.push(vec);
                }
            }
        }
        let snapshot = data.clone();
        drop(data);
        if let Err(e) = persist(&dir, &snapshot) {
            warn!(error = %e, "failed to persist search index");
        } else {
            info!(dir = %dir.display(), docs = snapshot.ids.len(), "search index persisted");
        }
    }
}

/// Batch embeddings through an OpenAI-compatible endpoint.
/// Embed texts through the configured OpenAI-shaped endpoint. Shared by
/// the local index and the xerj hybrid ingest/query paths (one embedder
/// for the whole search stack).
pub(crate) async fn embed(
    http: &reqwest::Client,
    cfg: &SearchConfig,
    texts: &[String],
) -> Result<Vec<Vec<f32>>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!("{}/v1/embeddings", cfg.embeddings_url.trim_end_matches('/'));
    let mut body = json!({ "input": texts });
    if let Some(model) = &cfg.model {
        body["model"] = json!(model);
    }
    let builder = http.post(&url).json(&body);
    let resp = builder
        .send()
        .await
        .map_err(|e| HavenError::Upstream(e.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(HavenError::Upstream(format!(
            "embeddings endpoint returned {status}"
        )));
    }
    let value: Value = resp
        .json()
        .await
        .map_err(|e| HavenError::Upstream(format!("embeddings non-JSON: {e}")))?;
    let rows = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| HavenError::Upstream("embeddings response missing data[]".into()))?;
    let mut out: Vec<(usize, Vec<f32>)> = rows
        .iter()
        .map(|row| {
            let idx = row.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let emb = row
                .get("embedding")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_f64)
                        .map(|x| x as f32)
                        .collect()
                })
                .unwrap_or_default();
            (idx, emb)
        })
        .collect();
    out.sort_by_key(|(i, _)| *i);
    if out.len() != texts.len() || out.iter().any(|(_, v)| v.is_empty()) {
        return Err(HavenError::Upstream(
            "embeddings response incomplete".into(),
        ));
    }
    Ok(out.into_iter().map(|(_, v)| v).collect())
}

async fn embed_one(http: &reqwest::Client, cfg: &SearchConfig, text: &str) -> Result<Vec<f32>> {
    let mut vecs = embed(http, cfg, std::slice::from_ref(&text.to_string())).await?;
    Ok(vecs.pop().unwrap_or_default())
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

fn normalize(v: &mut [f32]) {
    let n = dot(v, v).sqrt();
    if n > 1e-12 {
        for x in v.iter_mut() {
            *x /= n;
        }
    }
}

fn snippet(text: &str, max: usize) -> String {
    text.chars().take(max.max(1)).collect()
}

fn persist(dir: &Path, data: &IndexData) -> Result<()> {
    fs::create_dir_all(dir)
        .map_err(|e| HavenError::Config(format!("index dir {}: {e}", dir.display())))?;
    let meta = json!({
        "magic": MAGIC,
        "version": VERSION,
        "dim": data.dim,
        "ids": data.ids,
        "snippets": data.snippets,
    });
    let bytes = serde_json::to_vec(&meta).map_err(HavenError::Json)?;
    fs::write(dir.join(META_FILE), bytes)
        .map_err(|e| HavenError::Config(format!("write meta: {e}")))?;
    let mut buf = Vec::with_capacity(data.vecs.len() * data.dim * 4);
    for vec in &data.vecs {
        for x in vec {
            buf.extend_from_slice(&x.to_le_bytes());
        }
    }
    fs::write(dir.join(VEC_FILE), buf)
        .map_err(|e| HavenError::Config(format!("write vectors: {e}")))?;
    Ok(())
}

fn load(dir: &Path) -> Result<IndexData> {
    let meta_raw = fs::read(dir.join(META_FILE))
        .map_err(|e| HavenError::NotFound(format!("{}: {e}", dir.display())))?;
    let meta: Value = serde_json::from_slice(&meta_raw).map_err(HavenError::Json)?;
    if meta.get("magic").and_then(Value::as_str) != Some(MAGIC) {
        return Err(HavenError::Config("index meta: bad magic".into()));
    }
    if meta.get("version").and_then(Value::as_u64) != Some(VERSION as u64) {
        return Err(HavenError::Config("index meta: unsupported version".into()));
    }
    let dim = meta.get("dim").and_then(Value::as_u64).unwrap_or(0) as usize;
    let ids: Vec<String> = serde_json::from_value(meta.get("ids").cloned().unwrap_or(json!([])))
        .map_err(HavenError::Json)?;
    let snippets: Vec<String> =
        serde_json::from_value(meta.get("snippets").cloned().unwrap_or(json!([])))
            .map_err(HavenError::Json)?;
    if ids.len() != snippets.len() {
        return Err(HavenError::Config(
            "index meta: ids/snippets mismatch".into(),
        ));
    }
    let raw =
        fs::read(dir.join(VEC_FILE)).map_err(|e| HavenError::NotFound(format!("vectors: {e}")))?;
    let expected = ids.len() * dim;
    if raw.len() != expected * 4 {
        return Err(HavenError::Config(format!(
            "vectors.bin: {} bytes, expected {}",
            raw.len(),
            expected * 4
        )));
    }
    let mut vecs = Vec::with_capacity(ids.len());
    for i in 0..ids.len() {
        let row = &raw[i * dim * 4..(i + 1) * dim * 4];
        vecs.push(
            row.as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect(),
        );
    }
    Ok(IndexData {
        dim,
        ids,
        snippets,
        vecs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reindexer::Reindexer;
    use haven_common::config::SearchBackend;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// Deterministic fake embedder: 8-dim bag-of-bytes hashing. Texts that
    /// share content get similar vectors - enough to test ranking logic.
    fn fake_vec(text: &str) -> Vec<f32> {
        let mut v = vec![0.0f32; 8];
        for b in text.as_bytes() {
            v[(*b as usize) % 8] += 1.0;
        }
        v
    }

    /// Serve OpenAI-shaped embeddings responses forever, content-dependent.
    fn serve_embeddings(listener: TcpListener, flipped: Arc<AtomicBool>) {
        for stream in listener.incoming() {
            let mut sock = match stream {
                Ok(s) => s,
                Err(_) => return,
            };
            let mut data = Vec::new();
            let mut buf = [0u8; 16384];
            loop {
                let header_end = data
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4);
                let clen = content_length(&data);
                let satisfied = match (header_end, clen) {
                    (Some(h), Some(c)) => data.len() >= h + c,
                    (Some(_), None) => true,
                    _ => false,
                };
                if satisfied {
                    break;
                }
                match sock.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => data.extend_from_slice(&buf[..n]),
                }
            }
            let body_start = data
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|p| p + 4)
                .unwrap_or(0);
            let body: Value = serde_json::from_slice(&data[body_start..]).unwrap_or(Value::Null);
            let texts: Vec<String> = body
                .get("input")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let rows: Vec<Value> = texts
                .iter()
                .enumerate()
                .map(|(i, t)| json!({ "index": i, "embedding": fake_vec(t) }))
                .collect();
            let out = json!({ "data": rows }).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                out.len(),
                out
            );
            let _ = sock.write_all(resp.as_bytes());
            flipped.store(true, Ordering::SeqCst);
        }
    }

    fn content_length(data: &[u8]) -> Option<usize> {
        let head = String::from_utf8_lossy(data);
        head.split("\r\n").find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
    }

    fn test_cfg(addr: &std::net::SocketAddr) -> SearchConfig {
        SearchConfig {
            backend: Some(SearchBackend::Local),
            embeddings_url: format!("http://{addr}"),
            timeout_secs: 5,
            ..Default::default()
        }
    }

    #[test]
    fn persist_load_roundtrip() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let data = IndexData {
            dim: 3,
            ids: vec!["a".into(), "b".into()],
            snippets: vec!["s1".into(), "s2".into()],
            vecs: vec![vec![1.0, 0.0, 0.0], vec![0.0, 0.5, 0.5]],
        };
        persist(dir.path(), &data).expect("persist");
        let back = load(dir.path()).expect("load");
        assert_eq!(back.dim, 3);
        assert_eq!(back.ids, data.ids);
        assert_eq!(back.snippets, data.snippets);
        assert_eq!(back.vecs, data.vecs);
    }

    #[tokio::test]
    async fn push_search_rank_and_persist() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let index_dir = dir.path().join(".haven").join("index");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let flipped = Arc::new(AtomicBool::new(false));
        {
            let f = flipped.clone();
            std::thread::spawn(move || serve_embeddings(listener, f));
        }

        let cfg = test_cfg(&addr);
        let index = QwenIndex::open(index_dir.clone(), cfg.clone()).expect("open");
        index.reindex(&[
            (
                "docA".to_string(),
                "retainer for <Email_0> wire transfer today".to_string(),
            ),
            (
                "docB".to_string(),
                "birthday party planning notes".to_string(),
            ),
        ]);

        // the worker must embed + persist both docs
        let deadline = Instant::now() + Duration::from_secs(5);
        let meta_path = index_dir.join(META_FILE);
        while !meta_path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(meta_path.exists(), "index never persisted");
        let meta: Value =
            serde_json::from_slice(&std::fs::read(&meta_path).expect("read")).expect("meta json");
        assert_eq!(meta["magic"], MAGIC);
        assert_eq!(meta["ids"].as_array().expect("ids").len(), 2);

        // search ranks docA first for "retainer"; snippet keeps placeholders
        let http = reqwest::Client::new();
        let res = index
            .search(&http, &cfg, "retainer", 2)
            .await
            .expect("search");
        let hits = res["hits"].as_array().expect("hits");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0]["doc_id"], "docA");
        assert!(hits[0]["snippet"]
            .as_str()
            .expect("snippet")
            .contains("<Email_0>"));
        let _ = flipped.load(Ordering::SeqCst);
    }
}
