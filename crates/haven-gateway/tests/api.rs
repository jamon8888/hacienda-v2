//! Integration tests: the full M1 flow through the real router (health,
//! scan, clean, annotation, restore contract, audit), the search readers
//! (local Qwen GGUF index against a mock embeddings endpoint; legacy xerj
//! sidecar against a mock sidecar), the refusal paths for engines whose
//! real adapters are not wired yet (extraction xberg, detection gliner),
//! and the loopback-only startup guard.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt; // oneshot

use haven_common::config::HavenConfig;
use haven_common::error::HavenError;
use haven_gateway::{assemble, routes};

fn toml_config(root: &std::path::Path, xerj: Option<&str>) -> String {
    let root = toml::Value::String(root.to_string_lossy().into_owned()).to_string();
    let mut s = format!(
        "[server]\nbind = \"127.0.0.1\"\nrest_port = 8090\nproxy_port = 8787\ntoken = \"test-token\"\n\n\
         [workspace]\nroot = {root}\n\n\
         [policy]\nagent_restore = \"full\"\nui_restore = \"full\"\n",
    );
    if let Some(url) = xerj {
        // Sidecar mode needs BOTH halves of the hybrid search: the xerj
        // ES-compatible surface AND the local embeddings endpoint (the
        // mock serves both on one address).
        s.push_str(&format!(
            "\n[search]\nbackend = \"sidecar\"\nbase_url = \"{url}\"\nembeddings_url = \"{url}\"\n"
        ));
    }
    s
}

#[test]
fn toml_config_preserves_windows_style_path() {
    let root = std::path::Path::new(r"C:\Users\Example\Documents");
    let config: HavenConfig = toml::from_str(&toml_config(root, None)).expect("config parses");
    assert_eq!(config.workspace.root, root);
}

fn app_with(root: &std::path::Path, xerj: Option<String>) -> axum::Router {
    let config: HavenConfig =
        toml::from_str(&toml_config(root, xerj.as_deref())).expect("test config parses");
    let (state, _token) = assemble(config).expect("assemble");
    routes::router(state)
}

fn app(root: &std::path::Path) -> axum::Router {
    app_with(root, None)
}

async fn json_of(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json body")
}

fn req(method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .expect("body"),
        None => b.body(Body::empty()).expect("body"),
    }
}

#[tokio::test]
async fn full_flow_scan_clean_annotate_restore() {
    let tmp = TempDir::new().expect("tmpdir");
    std::fs::write(
        tmp.path().join("case.md"),
        "Contact Ada Example at ada@example.invalid, IBAN GB82 WEST 1234 5698 7654 32, born 1990-12-31.",
    )
    .expect("fixture");
    let router = app(tmp.path());

    // 1. health is exempt from auth
    let res = router
        .clone()
        .oneshot(req("GET", "/v1/health", None, None))
        .await
        .expect("health");
    assert_eq!(res.status(), StatusCode::OK);

    // 2. auth required elsewhere
    let res = router
        .clone()
        .oneshot(req("GET", "/v1/documents", None, None))
        .await
        .expect("documents");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // 3. scan ingests the fixture
    let res = router
        .clone()
        .oneshot(req("POST", "/v1/scan", Some("test-token"), Some(json!({}))))
        .await
        .expect("scan");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    assert_eq!(v["scanned"], 1);
    let doc_id = v["documents"][0]["doc_id"]
        .as_str()
        .expect("doc_id")
        .to_string();
    assert!(v["documents"][0]["placeholders"].as_u64().expect("ph") >= 3);

    // 4. clean view hides the raw email behind placeholders
    let res = router
        .clone()
        .oneshot(req(
            "GET",
            &format!("/v1/documents/{doc_id}/clean"),
            Some("test-token"),
            None,
        ))
        .await
        .expect("clean");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    let clean = v["clean_markdown"].as_str().expect("clean");
    assert!(!clean.contains("ada@example.invalid"));
    assert!(clean.contains("<Email_"));
    assert!(clean.contains("<Iban_"));

    // 5. manual annotation of the missed person bumps the version
    let res = router
        .clone()
        .oneshot(req(
            "POST",
            "/v1/annotations",
            Some("test-token"),
            Some(json!({ "doc_id": doc_id, "text": "Ada Example", "kind": "person" })),
        ))
        .await
        .expect("annotate");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    assert_eq!(v["document"]["version"], 2);
    assert_eq!(v["document"]["status"], "annotated");

    // 6. restore refuses unknown placeholders (gaze contract)
    let res = router
        .clone()
        .oneshot(req(
            "POST",
            "/v1/restore",
            Some("test-token"),
            Some(json!({ "doc_id": doc_id, "placeholders": ["<Name_9>"] })),
        ))
        .await
        .expect("restore-refuse");
    assert_eq!(res.status(), StatusCode::CONFLICT);

    // 7. restore returns originals for known placeholders
    let res = router
        .clone()
        .oneshot(req(
            "POST",
            "/v1/restore",
            Some("test-token"),
            Some(json!({ "doc_id": doc_id, "placeholders": ["<Name_0>", "<Email_0>"] })),
        ))
        .await
        .expect("restore-ok");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    assert_eq!(v["restored"]["<Name_0>"], "Ada Example");
    assert_eq!(v["restored"]["<Email_0>"], "ada@example.invalid");

    // 8. audit trail recorded the story
    let res = router
        .clone()
        .oneshot(req("GET", "/v1/audit?limit=50", Some("test-token"), None))
        .await
        .expect("audit");
    let v = json_of(res).await;
    let actions: Vec<&str> = v["records"]
        .as_array()
        .expect("records")
        .iter()
        .map(|r| r["action"].as_str().expect("action"))
        .collect();
    assert!(actions.contains(&"ingest"));
    assert!(actions.contains(&"annotate"));
    assert!(actions.contains(&"restore"));
}

#[test]
fn refuses_non_loopback_bind_without_opt_in() {
    // PRD chapter 8: loopback is the trust boundary; the gateway refuses
    // to start on a wider bind unless [server] expose_network = true.
    let tmp = TempDir::new().expect("tmpdir");
    let mut config: HavenConfig =
        toml::from_str(&toml_config(tmp.path(), None)).expect("config parses");
    config.server.bind = "0.0.0.0".into();
    let err = match assemble(config.clone()) {
        Err(e) => e,
        Ok(_) => panic!("must refuse non-loopback bind"),
    };
    assert!(matches!(err, HavenError::Config(_)));

    config.server.expose_network = true;
    let (_state, _token) = assemble(config).expect("explicit opt-in accepted");
}

fn content_length(data: &[u8]) -> Option<usize> {
    let head = String::from_utf8_lossy(data);
    head.split("\r\n").find_map(|l| {
        l.to_ascii_lowercase()
            .strip_prefix("content-length:")
            .and_then(|v| v.trim().parse::<usize>().ok())
    })
}

/// Minimal async xerj sidecar speaking the REAL contract: the ES-compatible
/// surface (`PUT /{index}` create, `PUT /{index}/_doc/:id` passages,
/// `POST /{index}/_search` hybrid) plus the OpenAI-shaped embeddings
/// endpoint the gateway shares with the local reader. Flags the first
/// passage push.
async fn start_mock_xerj() -> (std::net::SocketAddr, Arc<AtomicBool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let indexed = Arc::new(AtomicBool::new(false));
    let flag = indexed.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => return,
            };
            let flag = flag.clone();
            tokio::spawn(async move {
                // keep-alive: serve requests until the client hangs up
                // (reqwest reuses pooled connections between pushes)
                loop {
                    let mut data: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 16384];
                    loop {
                        let header_end = data
                            .windows(4)
                            .position(|w| w == b"\r\n\r\n")
                            .map(|p| p + 4);
                        let satisfied = match (header_end, content_length(&data)) {
                            (Some(h), Some(c)) => data.len() >= h + c,
                            (Some(_), None) => true,
                            _ => false,
                        };
                        if satisfied {
                            break;
                        }
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => data.extend_from_slice(&buf[..n]),
                        }
                    }
                    if data.is_empty() {
                        return;
                    }
                    let req = String::from_utf8_lossy(&data).to_string();
                    let body = if req.starts_with("POST /v1/embeddings") {
                        // OpenAI shape; deterministic 8-dim vectors
                        let payload = req.split("\r\n\r\n").nth(1).unwrap_or("{}");
                        let parsed: Value = serde_json::from_str(payload).unwrap_or(json!({}));
                        let n = parsed
                            .get("input")
                            .and_then(Value::as_array)
                            .map(|a| a.len())
                            .unwrap_or(1);
                        let vec = json!(fake_vec("passage")).to_string();
                        let rows: Vec<String> = (0..n)
                            .map(|i| format!("{{\"index\":{i},\"embedding\":{vec}}}"))
                            .collect();
                        format!("{{\"data\": [{}]}}", rows.join(","))
                    } else if req.starts_with("POST") {
                        json!({
                            "hits": { "hits": [ {
                                "_id": "doc-x__p0",
                                "_score": 0.91,
                                "_source": {
                                    "content": "retainer for <Email_0>",
                                    "source_id": "doc-x",
                                    "passage_no": 0,
                                    "anchor": ""
                                }
                            } ] }
                        })
                        .to_string()
                    } else {
                        flag.store(true, Ordering::SeqCst);
                        "ok".to_string()
                    };
                    let _ = sock
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                                body.len(),
                                body
                            )
                            .as_bytes(),
                        )
                        .await;
                }
            });
        }
    });
    (addr, indexed)
}

#[tokio::test]
async fn search_and_delta_reindex_via_xerj() {
    let tmp = TempDir::new().expect("tmpdir");
    std::fs::write(
        tmp.path().join("case.md"),
        "Mail ada@example.invalid about the retainer.",
    )
    .expect("fixture");
    let (addr, indexed) = start_mock_xerj().await;
    let router = app_with(tmp.path(), Some(format!("http://{addr}")));

    // 1. scan pushes the CLEAN text to the sidecar (worker thread)
    let res = router
        .clone()
        .oneshot(req("POST", "/v1/scan", Some("test-token"), Some(json!({}))))
        .await
        .expect("scan");
    assert_eq!(res.status(), StatusCode::OK);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !indexed.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        indexed.load(Ordering::SeqCst),
        "xerj index push never arrived"
    );

    // 2. /v1/search proxies the query; hits carry placeholders, not PII
    let res = router
        .clone()
        .oneshot(req(
            "POST",
            "/v1/search",
            Some("test-token"),
            Some(json!({ "query": "retainer", "k": 5 })),
        ))
        .await
        .expect("search");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    assert_eq!(v["hits"][0]["snippet"], "retainer for <Email_0>");

    // 3. the audit records the search event but never the query content
    let res = router
        .clone()
        .oneshot(req("GET", "/v1/audit?limit=50", Some("test-token"), None))
        .await
        .expect("audit");
    let v = json_of(res).await;
    let text = v.to_string();
    assert!(text.contains("\"search\""));
    assert!(
        !text.contains("retainer"),
        "query content must not be stored"
    );
}

fn app_toml(toml: String) -> axum::Router {
    let config: HavenConfig = toml::from_str(&toml).expect("test config parses");
    let (state, _token) = assemble(config).expect("assemble");
    routes::router(state)
}

/// Deterministic fake embedder: 8-dim bag-of-bytes hashing; texts that
/// share content get similar vectors, enough to assert ranking.
fn fake_vec(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; 8];
    for b in text.as_bytes() {
        v[(*b as usize) % 8] += 1.0;
    }
    v
}

/// Minimal async embeddings endpoint (OpenAI shape) for the local reader.
async fn start_mock_embeddings() -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => return,
            };
            tokio::spawn(async move {
                let mut data: Vec<u8> = Vec::new();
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
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => data.extend_from_slice(&buf[..n]),
                    }
                }
                let body_start = data
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                    .unwrap_or(0);
                let body: Value =
                    serde_json::from_slice(&data[body_start..]).unwrap_or(Value::Null);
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
                let _ = sock
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            out.len(),
                            out
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn local_qwen_search_flow() {
    let tmp = TempDir::new().expect("tmpdir");
    std::fs::write(
        tmp.path().join("case.md"),
        "The retainer was signed. Mail ada@example.invalid for details.",
    )
    .expect("fixture");
    let addr = start_mock_embeddings().await;
    let toml = format!(
        "{}\n[search]\nbackend = \"local\"\nembeddings_url = \"http://{addr}\"\n",
        toml_config(tmp.path(), None)
    );
    let router = app_toml(toml);

    // 1. health reports the local reader
    let res = router
        .clone()
        .oneshot(req("GET", "/v1/health", None, None))
        .await
        .expect("health");
    let v = json_of(res).await;
    assert_eq!(v["search"], "local-qwen");

    // 2. scan embeds the clean text into the persisted index
    let res = router
        .clone()
        .oneshot(req("POST", "/v1/scan", Some("test-token"), Some(json!({}))))
        .await
        .expect("scan");
    assert_eq!(res.status(), StatusCode::OK);

    let meta = tmp.path().join(".haven/index/meta.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !meta.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(meta.exists(), "local index never persisted");

    // 3. search returns a hit whose snippet carries only placeholders
    let res = router
        .clone()
        .oneshot(req(
            "POST",
            "/v1/search",
            Some("test-token"),
            Some(json!({ "query": "retainer", "k": 3 })),
        ))
        .await
        .expect("search");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    let hits = v["hits"].as_array().expect("hits");
    assert!(!hits.is_empty());
    assert!(
        hits[0]["snippet"]
            .as_str()
            .expect("snippet")
            .contains("<Email_0>"),
        "snippet must be clean text, got: {}",
        hits[0]["snippet"]
    );
    let raw = v.to_string();
    assert!(
        !raw.contains("ada@example.invalid"),
        "search must never leak originals: {raw}"
    );
}

#[test]
fn assembly_xberg_engine_gating() {
    let tmp = TempDir::new().expect("tmpdir");
    let toml = format!(
        "{}\n[extraction]\nengine = \"xberg\"\n",
        toml_config(tmp.path(), None)
    );
    let config: HavenConfig = toml::from_str(&toml).expect("test config parses");
    #[cfg(feature = "xberg")]
    {
        // the real engine ships behind the feature: assembly succeeds
        let (_state, _token) = assemble(config).expect("xberg assembles with the feature");
    }
    #[cfg(not(feature = "xberg"))]
    {
        // AppState carries no Debug, so match instead of expect_err.
        let err = match assemble(config) {
            Err(e) => e,
            Ok(_) => panic!("xberg must refuse to assemble without the feature"),
        };
        assert!(matches!(err, HavenError::Config(_)));
    }
}

#[test]
fn assembly_refuses_unavailable_gliner_engine() {
    let tmp = TempDir::new().expect("tmpdir");
    let toml = format!(
        "{}\n[detection]\nengine = \"gliner\"\n",
        toml_config(tmp.path(), None)
    );
    let config: HavenConfig = toml::from_str(&toml).expect("test config parses");
    // AppState carries no Debug, so match instead of expect_err.
    let err = match assemble(config) {
        Err(e) => e,
        Ok(_) => panic!("gliner without a model_path must refuse to assemble"),
    };
    assert!(matches!(err, HavenError::Config(_)));

    // With a model directory given, refusal now depends on the build: the
    // default build does not compile the ONNX backend and refuses, while a
    // `gliner`-feature build either assembles or refuses on a bad model
    // path - both are Config errors, never a silent fallback.
    let tmp = TempDir::new().expect("tmpdir");
    let toml = format!(
        "{}\n[detection]\nengine = \"gliner\"\nmodel_path = \"/tmp/models/gliner\"\n",
        toml_config(tmp.path(), None)
    );
    let config: HavenConfig = toml::from_str(&toml).expect("test config parses");
    match assemble(config) {
        Err(HavenError::Config(_)) => {}
        Err(_) => panic!("expected a Config error"),
        Ok(_) => panic!("gliner assembled without the gliner feature?!"),
    }
}

#[tokio::test]
async fn ui_shell_served_without_auth_and_review_endpoint() {
    let tmp = TempDir::new().expect("tmpdir");
    std::fs::write(
        tmp.path().join("case.md"),
        "Contact Ada Example at ada@example.invalid, IBAN GB82 WEST 1234 5698 7654 32, born 1990-12-31.",
    )
    .expect("fixture");
    let router = app(tmp.path());

    // The UI shell carries no data, so it is auth-exempt like health.
    let res = router
        .clone()
        .oneshot(req("GET", "/ui", None, None))
        .await
        .expect("ui");
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers()["content-type"]
        .to_str()
        .expect("ct")
        .starts_with("text/html"));
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    let html = std::str::from_utf8(&bytes).expect("utf8");
    assert!(html.contains("HAVEN"), "ui shell marker missing");
    assert!(
        !html.contains("test-token"),
        "no secrets baked into the shell"
    );

    // The review view needs auth...
    let res = router
        .clone()
        .oneshot(req("POST", "/v1/scan", Some("test-token"), Some(json!({}))))
        .await
        .expect("scan");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    let doc_id = v["documents"][0]["doc_id"]
        .as_str()
        .expect("doc_id")
        .to_string();
    let res = router
        .clone()
        .oneshot(req(
            "GET",
            &format!("/v1/documents/{doc_id}/review"),
            None,
            None,
        ))
        .await
        .expect("review without token");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // ...and then returns source text plus manifest offsets, never originals.
    let res = router
        .clone()
        .oneshot(req(
            "GET",
            &format!("/v1/documents/{doc_id}/review"),
            Some("test-token"),
            None,
        ))
        .await
        .expect("review");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    let raw = v["raw_text"].as_str().expect("raw_text");
    assert!(raw.contains("ada@example.invalid"));
    let entries = v["entries"].as_array().expect("entries");
    assert!(entries.len() >= 3, "email + iban + dob expected");
    for e in entries {
        assert!(e["placeholder"].as_str().is_some(), "placeholder missing");
        assert!(
            e.get("original").is_none(),
            "entries must not carry originals"
        );
        let s = e["start"].as_u64().expect("start") as usize;
        let n = e["end"].as_u64().expect("end") as usize;
        assert!(s < n && n <= raw.len(), "offsets must point into the text");
    }
}

/// Minimal OpenAI-shaped chat endpoint for the ask path (ADR-10): answers
/// with a canned `[F1]`-citing completion and captures the last request
/// body so tests can assert the numbered fact listing the reader saw.
async fn start_mock_chat() -> (std::net::SocketAddr, Arc<std::sync::Mutex<String>>) {
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen_srv = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = match listener.accept().await {
                Ok(v) => v,
                Err(_) => return,
            };
            let seen_srv = seen_srv.clone();
            tokio::spawn(async move {
                let mut data: Vec<u8> = Vec::new();
                let mut buf = [0u8; 16384];
                loop {
                    let header_end = data
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|p| p + 4);
                    let satisfied = match (header_end, content_length(&data)) {
                        (Some(h), Some(c)) => data.len() >= h + c,
                        (Some(_), None) => true,
                        _ => false,
                    };
                    if satisfied {
                        break;
                    }
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => data.extend_from_slice(&buf[..n]),
                    }
                }
                let body_start = data
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                    .unwrap_or(0);
                *seen_srv.lock().expect("seen lock") =
                    String::from_utf8_lossy(&data[body_start..]).to_string();
                let out = json!({
                    "choices": [ { "message": { "content": "Le delai est de trente jours [F1]." } } ]
                })
                .to_string();
                let _ = sock
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                            out.len(),
                            out
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    (addr, seen)
}

/// Ask without `search.answers_url`: the route must fail CLOSED - 200
/// with the UNKNOWN envelope, never an error page, never a guess.
#[tokio::test]
async fn ask_fails_closed_without_reader() {
    let tmp = TempDir::new().expect("tmpdir");
    std::fs::write(
        tmp.path().join("case.md"),
        "Article 1: Le delai de conservation est de trente jours.\nMail ada@example.invalid about the retainer.",
    )
    .expect("fixture");
    let router = app(tmp.path());

    let res = router
        .clone()
        .oneshot(req("POST", "/v1/scan", Some("test-token"), Some(json!({}))))
        .await
        .expect("scan");
    assert_eq!(res.status(), StatusCode::OK);

    let res = router
        .clone()
        .oneshot(req(
            "POST",
            "/v1/ask",
            Some("test-token"),
            Some(json!({ "question": "Quel est le delai?" })),
        ))
        .await
        .expect("ask");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    assert_eq!(v["status"], "UNKNOWN");
    assert!(v["answer"].is_null());
    assert!(
        v["reason"].as_str().unwrap_or("").contains("answers_url"),
        "reason must name the missing reader: {}",
        v["reason"]
    );
    assert_eq!(v["reader"], "none");
    assert!(v["evidence"].as_array().expect("evidence").is_empty());

    // The ledger itself is live even without a reader: facts are cut from
    // the CLEAN text only.
    let res = router
        .oneshot(req("GET", "/v1/facts", Some("test-token"), None))
        .await
        .expect("facts");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    assert!(v["total"].as_u64().expect("total") >= 1);
    let raw = v.to_string();
    assert!(raw.contains("<Email_0>"), "facts carry clean text: {raw}");
    assert!(
        !raw.contains("ada@example.invalid"),
        "the fact ledger must never carry originals: {raw}"
    );
}

/// Full ANSWER path: clean facts -> numbered listing -> local reader ->
/// cited answer, with the reader prompt provably free of originals.
#[tokio::test]
async fn ask_answers_from_facts_with_local_reader() {
    let tmp = TempDir::new().expect("tmpdir");
    std::fs::write(
        tmp.path().join("case.md"),
        "Article 1: Le delai de conservation est de trente jours.\nMail ada@example.invalid about the retainer.",
    )
    .expect("fixture");
    let embed_addr = start_mock_embeddings().await;
    let (chat_addr, seen) = start_mock_chat().await;
    let toml = format!(
        "{}\n[search]\nbackend = \"local\"\nembeddings_url = \"http://{embed_addr}\"\nanswers_url = \"http://{chat_addr}\"\n",
        toml_config(tmp.path(), None)
    );
    let router = app_toml(toml);

    let res = router
        .clone()
        .oneshot(req("POST", "/v1/scan", Some("test-token"), Some(json!({}))))
        .await
        .expect("scan");
    assert_eq!(res.status(), StatusCode::OK);
    let meta = tmp.path().join(".haven/index/meta.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !meta.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(meta.exists(), "local index never persisted");

    let res = router
        .clone()
        .oneshot(req(
            "POST",
            "/v1/ask",
            Some("test-token"),
            Some(json!({ "question": "Quel est le delai de conservation?" })),
        ))
        .await
        .expect("ask");
    assert_eq!(res.status(), StatusCode::OK);
    let v = json_of(res).await;
    assert_eq!(v["status"], "ANSWER");
    assert_eq!(v["reader"], "local-qwen-gguf");
    let answer = v["answer"].as_str().expect("answer");
    assert!(answer.contains("[F1]"), "answer must cite facts: {answer}");
    let evidence = v["evidence"].as_array().expect("evidence");
    assert!(!evidence.is_empty(), "answer needs evidence");
    for e in evidence {
        assert!(e["fact_id"].as_str().is_some(), "evidence carries fact ids");
        assert!(
            !e["text"]
                .as_str()
                .unwrap_or("")
                .contains("ada@example.invalid"),
            "evidence must be clean text"
        );
    }

    // The reader only ever saw the numbered clean facts + the question.
    let prompt = seen.lock().expect("seen lock").clone();
    assert!(
        prompt.contains("[F1]"),
        "prompt carries the numbered listing: {prompt}"
    );
    assert!(
        prompt.contains("Quel est le delai"),
        "prompt carries the question"
    );
    assert!(
        !prompt.contains("ada@example.invalid"),
        "the reader prompt must never carry originals: {prompt}"
    );
}
