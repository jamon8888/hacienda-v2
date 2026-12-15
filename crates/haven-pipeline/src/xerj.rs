//! xerj sidecar adapter (PRD chapter 5.4, ADR-9) - the REAL engine.
//!
//! xerj (github.com/xerj-org/xerj, Apache-2.0) is a single Rust binary
//! that speaks the Elasticsearch-compatible API on `127.0.0.1:9200`: BM25,
//! dense-vector kNN and hybrid retrieval (RRF or linear fusion) in one
//! query. This adapter rides that surface:
//!
//! - ingest (`Reindexer`): the clean text is split into article-aware
//!   passages ([`crate::legal::passages`]), each passage is embedded by
//!   the local Qwen endpoint ([`crate::qwen::embed`]), and pushed with
//!   `PUT {base_url}/{index_name}/_doc/{doc_id}__p{n}` carrying
//!   `{content, vector, source_id, passage_no, anchor}`; the index is
//!   created on first push with a cosine `dense_vector` mapping.
//! - query (`search`): the query is embedded locally (with the corpus
//!   `query_prefix`), then one hybrid request fuses the BM25 leg
//!   (`match` on `content`) and the kNN leg per the official recipe
//!   (xerj.org/docs/recipes/hybrid-search):
//!
//! ```json
//! { "query": { "hybrid": { "queries": [
//!     { "query": { "match":  { "content": "..." } }, "weight": 1.0 },
//!     { "query": { "knn": { "field": "vector",
//!                           "query_vector": [...], "k": N } }, "weight": 1.0 }
//!   ], "fusion": "rrf" } } }
//! ```
//!
//! Out of scope per the PRD (5.4): the fact store, Query-1/Reader-1 model
//! bundles, and `rerank` (it ships results to an external API - egress,
//! forbidden by the HAVEN threat model). Queries stay local and the audit
//! stores only their length; hits carry clean-text snippets, so an agent
//! can never receive raw PII through this route.
//!
//! Indexing is fire-and-forget delta reindexing, so `XerjClient` runs a
//! background worker thread with its own tiny tokio runtime fed by an mpsc
//! channel; `reindex()` never blocks the request path.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};

use serde_json::{json, Value};
use tracing::{info, warn};

use haven_common::config::SearchConfig;
use haven_common::error::{HavenError, Result};

use crate::legal::passages;
use crate::qwen;

pub struct XerjClient {
    tx: Sender<(String, String)>,
}

impl XerjClient {
    /// Spawn the background indexer thread. The worker builds its own
    /// reqwest client on its own current-thread runtime - sharing one
    /// async client across runtimes drags the connection pool into the
    /// wrong reactor. Dropping the client (or the whole process) simply
    /// closes the channel; the worker drains and exits.
    pub fn start(base_url: String, cfg: SearchConfig) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let base = base_url.trim_end_matches('/').to_string();
        let spawned = std::thread::Builder::new()
            .name("haven-xerj".into())
            .spawn(move || run_worker(base, cfg, rx));
        if let Err(e) = spawned {
            tracing::error!(error = %e, "failed to spawn xerj worker thread");
        }
        Self { tx }
    }
}

impl super::reindexer::Reindexer for XerjClient {
    fn reindex(&self, docs: &[(String, String)]) {
        for (doc_id, clean_text) in docs {
            if let Err(e) = self.tx.send((doc_id.clone(), clean_text.clone())) {
                warn!(error = %e, "xerj worker channel closed; dropping reindex request");
                break;
            }
        }
    }
}

/// Create the corpus index once per process (idempotent: the ES-compat
/// layer answers 400 resource_already_exists on the second call, which is
/// success here). `dim` comes from the first embedding so the mapping
/// always matches the embedder.
async fn ensure_index(
    http: &reqwest::Client,
    base: &str,
    index: &str,
    dim: usize,
    created: &AtomicBool,
) -> Result<()> {
    if created.load(Ordering::Relaxed) {
        return Ok(());
    }
    let url = format!("{base}/{index}");
    let body = json!({
        "mappings": {
            "properties": {
                "content": { "type": "text" },
                "vector": { "type": "dense_vector", "dims": dim, "similarity": "cosine" },
                "source_id": { "type": "keyword" },
                "passage_no": { "type": "integer" },
                "anchor": { "type": "text" }
            }
        }
    });
    let resp = http
        .put(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| HavenError::Upstream(e.to_string()))?;
    let status = resp.status();
    if status.is_success() {
        info!(index = %index, dim, "xerj corpus index ensured");
    } else {
        warn!(index = %index, %status, "xerj index create answered non-2xx (already exists is fine)");
    }
    created.store(true, Ordering::Relaxed);
    Ok(())
}

fn run_worker(base: String, cfg: SearchConfig, rx: Receiver<(String, String)>) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(error = %e, "xerj worker runtime failed to start");
            return;
        }
    };
    // The client must be born on the runtime that will use it; building
    // it is synchronous (only requests are async).
    let http = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(cfg.timeout_secs.max(1)))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "xerj worker http client failed to start");
            return;
        }
    };
    let index = cfg.index_name.clone();
    let created = AtomicBool::new(false);
    rt.block_on(async {
        for (doc_id, clean_text) in rx {
            // 1. article-aware passages of the clean text
            let ps = passages(&clean_text, cfg.passage_chars);
            if ps.is_empty() {
                continue;
            }
            // 2. embeddings for every passage (documents embed WITHOUT the
            //    query prefix - only queries carry the instruct prefix)
            let texts: Vec<String> = ps
                .iter()
                .map(|p| format!("{}\n{}", p.anchor, p.text))
                .collect();
            let vectors = match qwen::embed(&http, &cfg, &texts).await {
                Ok(v) => v,
                Err(e) => {
                    warn!(doc_id = %doc_id, error = %e, "xerj ingest embedding failed");
                    continue;
                }
            };
            if let Some(first) = vectors.first() {
                if let Err(e) = ensure_index(&http, &base, &index, first.len(), &created).await {
                    warn!(doc_id = %doc_id, error = %e, "xerj index ensure failed");
                    continue;
                }
            }
            // 3. one ES-compatible document per passage
            for (n, (p, vec)) in ps.iter().zip(&vectors).enumerate() {
                let url = format!("{base}/{index}/_doc/{doc_id}__p{n}");
                let body = json!({
                    "content": format!("{}\n{}", p.anchor, p.text),
                    "vector": vec,
                    "source_id": doc_id,
                    "passage_no": n,
                    "anchor": p.anchor,
                });
                match http.put(&url).json(&body).send().await {
                    Ok(resp) if resp.status().is_success() => {
                        info!(doc_id = %doc_id, passage = n, "pushed clean passage to xerj");
                    }
                    Ok(resp) => {
                        warn!(doc_id = %doc_id, passage = n, status = %resp.status(), "xerj passage push rejected");
                    }
                    Err(e) => {
                        warn!(doc_id = %doc_id, passage = n, error = %e, "xerj passage push failed");
                    }
                }
            }
        }
    });
}

/// Hybrid search over the sidecar: embed the query locally (Qwen, with the
/// corpus prefix), then one `POST /{index_name}/_search` fusing the BM25
/// leg (`match` on `content`) and the kNN leg with RRF - rank-based, so
/// BM25 and cosine scales never need normalising. Returns the HAVEN hit
/// shape `{"hits": [{"doc_id", "score", "snippet"}]}`, the same shape the
/// local reader answers, so downstream consumers are backend-agnostic.
pub async fn search(
    http: &reqwest::Client,
    cfg: &SearchConfig,
    query: &str,
    k: usize,
) -> Result<Value> {
    let base = cfg
        .base_url
        .as_deref()
        .ok_or_else(|| HavenError::Upstream("xerj sidecar not configured".into()))?
        .trim_end_matches('/')
        .to_string();
    let qtext = format!("{}{}", cfg.query_prefix, query);
    let qvecs = qwen::embed(http, cfg, std::slice::from_ref(&qtext)).await?;
    let qvec = qvecs.into_iter().next().unwrap_or_default();
    if qvec.is_empty() {
        return Err(HavenError::Upstream(
            "query embedding came back empty".into(),
        ));
    }
    let body = json!({
        "size": k,
        "query": {
            "hybrid": {
                "queries": [
                    { "query": { "match": { "content": query } }, "weight": 1.0 },
                    { "query": { "knn": { "field": "vector", "query_vector": qvec, "k": k } },
                      "weight": 1.0 }
                ],
                "fusion": "rrf"
            }
        }
    });
    let url = format!("{}/{}/_search", base, cfg.index_name.trim_end_matches('/'));
    let resp = http
        .post(&url)
        .json(&body)
        .send()
        .await
        .map_err(|e| HavenError::Upstream(e.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(HavenError::Upstream(format!(
            "xerj search returned {status}"
        )));
    }
    let value: Value = resp
        .json()
        .await
        .map_err(|e| HavenError::Upstream(format!("xerj returned non-JSON: {e}")))?;
    let mut hits = Vec::new();
    if let Some(rows) = value
        .get("hits")
        .and_then(|h| h.get("hits"))
        .and_then(Value::as_array)
    {
        for row in rows {
            let source = row.get("_source").cloned().unwrap_or(Value::Null);
            let doc_id = source
                .get("source_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    row.get("_id")
                        .and_then(Value::as_str)
                        .map(|id| id.split("__p").next().unwrap_or(id).to_string())
                });
            let Some(doc_id) = doc_id else { continue };
            let content = source
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            hits.push(json!({
                "doc_id": doc_id,
                "score": row.get("_score").cloned().unwrap_or(json!(0.0)),
                "snippet": content.chars().take(cfg.snippet_chars).collect::<String>(),
            }));
        }
    }
    Ok(json!({ "hits": hits }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reindexer::Reindexer;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const MOCK_DIM: usize = 8;

    /// Minimal HTTP/1.1 mock speaking both sides of the contract: the
    /// OpenAI-shaped embeddings endpoint (the Qwen reader) and the
    /// Elasticsearch-compatible xerj surface. Every request is captured.
    /// Keep-alive: requests are served on the same socket until the client
    /// hangs up, mirroring a real server (reqwest reuses pooled
    /// connections, and closing each socket races the next request).
    fn mock_server(listener: TcpListener, captured: Arc<Mutex<Vec<String>>>) {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            loop {
                let mut data = Vec::new();
                let mut buf = [0u8; 16384];
                loop {
                    let header_end = data
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|p| p + 4);
                    let satisfied = match (header_end, content_length(&data)) {
                        (Some(h), Some(cl)) => data.len() >= h + cl,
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
                if data.is_empty() {
                    break; // client closed the connection
                }
                captured
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(String::from_utf8_lossy(&data).to_string());
                let req_line = String::from_utf8_lossy(&data);
                let response = if req_line.starts_with("POST /v1/embeddings") {
                    let n_inputs = count_inputs(&req_line);
                    let vec = format!(
                        "[{}]",
                        (0..MOCK_DIM)
                            .map(|i| format!("{:.2}", 0.1 * i as f32))
                            .collect::<Vec<_>>()
                            .join(",")
                    );
                    let rows: Vec<String> = (0..n_inputs)
                        .map(|i| format!("{{\"index\":{i},\"embedding\":{vec}}}"))
                        .collect();
                    // the Content-Length must cover the WHOLE body, wrapper included
                    let body = format!("{{\"data\": [{}]}}", rows.join(","));
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if req_line.starts_with("POST") {
                    let body = "{\"hits\": {\"total\": {\"value\": 1, \"relation\": \"eq\"}, \
                        \"hits\": [{\"_id\": \"doc1__p0\", \"_score\": 0.033, \
                        \"_source\": {\"content\": \"Article 1\\nLa loi est generale.\", \
                        \"source_id\": \"doc1\", \"passage_no\": 0, \"anchor\": \"Article 1\"}}]}}";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_string()
                };
                if sock.write_all(response.as_bytes()).is_err() {
                    break;
                }
            }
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

    fn count_inputs(req: &str) -> usize {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or("[]");
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| v.get("input").and_then(Value::as_array).cloned())
            .map(|a| a.len())
            .unwrap_or(1)
    }

    fn free_addr() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        (listener, addr)
    }

    fn wait_for(captured: &Arc<Mutex<Vec<String>>>, n: usize, secs: u64) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let snapshot = captured.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if snapshot.len() >= n || Instant::now() > deadline {
                return snapshot;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn test_cfg(addr: &SocketAddr) -> SearchConfig {
        SearchConfig {
            base_url: Some(format!("http://{addr}")),
            embeddings_url: format!("http://{addr}"),
            index_name: "haven_clean".to_string(),
            passage_chars: 400,
            timeout_secs: 5,
            ..Default::default()
        }
    }

    const LEGAL_DOC: &str = "TITRE I\nArticle 1\nLa loi est l'expression de la volonte generale.\n\nArticle 2\nNul n'est tenu de faire autre chose que ce que l'ordre juridique etablit.";

    #[test]
    fn worker_indexes_article_passages_with_vectors() {
        let (listener, addr) = free_addr();
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let cap = captured.clone();
            std::thread::spawn(move || mock_server(listener, cap));
        }
        // sanity: the mock is reachable before the worker talks to it
        std::net::TcpStream::connect(addr).expect("mock up");

        let client = XerjClient::start(format!("http://{addr}"), test_cfg(&addr));
        // The reindexer receives CLEAN text only - the adapter contract.
        client.reindex(&[("doc1".to_string(), LEGAL_DOC.to_string())]);

        // embeddings + index create + one PUT per passage
        let reqs = wait_for(&captured, 4, 10);
        assert!(reqs.len() >= 4, "expected 4 requests, got {}", reqs.len());
        assert!(
            reqs.iter().any(|r| r.starts_with("POST /v1/embeddings")),
            "passages must be embedded by the configured local embedder"
        );
        let create = reqs
            .iter()
            .find(|r| r.starts_with("PUT /haven_clean HTTP"))
            .expect("index creation with mapping");
        assert!(
            create.contains("dense_vector"),
            "no dense_vector mapping: {create}"
        );
        assert!(
            create.contains(&format!("\"dims\":{MOCK_DIM}")),
            "wrong dims: {create}"
        );
        for n in 0..2 {
            let id = format!("doc1__p{n}");
            let put = reqs
                .iter()
                .find(|r| r.starts_with(&format!("PUT /haven_clean/_doc/{id} HTTP")))
                .unwrap_or_else(|| panic!("missing passage push {id}: {reqs:?}"));
            assert!(
                put.contains("\"source_id\":\"doc1\""),
                "clean source missing: {put}"
            );
            assert!(
                put.contains("\"vector\":[0.0,0.1"),
                "embedding vector missing: {put}"
            );
            assert!(
                put.contains(&format!("\"passage_no\":{n}")),
                "passage number missing: {put}"
            );
        }
        let body = reqs
            .iter()
            .find(|r| r.contains("doc1__p0"))
            .expect("p0 body");
        assert!(
            body.contains("Article 1") && body.contains("volonte generale"),
            "passage content must carry the anchor + article text: {body}"
        );
        // Privacy: the push must never carry anything but the text the
        // reindexer gave us (the fixture clean text has no placeholders).
        assert!(!reqs.iter().any(|r| r.contains("ORIGINAL")), "raw leak");
    }

    #[tokio::test]
    async fn search_sends_hybrid_rrf_and_returns_haven_hits() {
        let (listener, addr) = free_addr();
        let captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let cap = captured.clone();
            std::thread::spawn(move || mock_server(listener, cap));
        }
        let cfg = test_cfg(&addr);
        let http = reqwest::Client::new();
        let out = search(&http, &cfg, "volonte generale", 5)
            .await
            .expect("search");

        let reqs = captured.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let search_req = reqs
            .iter()
            .find(|r| r.starts_with("POST /haven_clean/_search"))
            .expect("hybrid query sent to the xerj index");
        assert!(
            search_req.contains("\"hybrid\""),
            "no hybrid query: {search_req}"
        );
        assert!(
            search_req.contains("\"fusion\":\"rrf\""),
            "no RRF fusion: {search_req}"
        );
        assert!(
            search_req.contains("\"match\":{\"content\""),
            "no BM25 leg: {search_req}"
        );
        assert!(
            search_req.contains("\"knn\":{\"field\":\"vector\""),
            "no kNN leg: {search_req}"
        );
        assert!(
            search_req.contains("\"query_vector\":[0.0,0.1"),
            "query not embedded locally: {search_req}"
        );

        let hits = out
            .get("hits")
            .and_then(Value::as_array)
            .expect("hits array");
        assert_eq!(hits.len(), 1, "mock answered one hit: {out}");
        assert_eq!(
            hits[0]["doc_id"],
            json!("doc1"),
            "source id wins over _id: {out}"
        );
        assert_eq!(hits[0]["score"], json!(0.033));
        let snippet = hits[0]["snippet"].as_str().expect("snippet");
        assert!(
            snippet.starts_with("Article 1"),
            "snippet from clean content: {snippet}"
        );
    }

    #[test]
    fn search_without_base_url_fails_closed() {
        let cfg = SearchConfig::default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("rt");
        let err = rt
            .block_on(async { search(&reqwest::Client::new(), &cfg, "q", 5).await })
            .expect_err("must fail closed without a sidecar");
        assert!(matches!(err, HavenError::Upstream(_)));
    }
}
