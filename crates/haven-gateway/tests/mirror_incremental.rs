//! HCV2-11 integration tests (issue #12): the incremental, quarantine-aware
//! agent mirror.
//!
//! Synthetic bilingual canaries only - no matter data, no real documents and
//! no live client configuration. These tests prove the content-hash cache,
//! atomic replacement of changed outputs, per-document stage/review state in
//! the trusted area, quarantine of uncertain extraction/detection across a
//! gateway restart, and authenticated steward clearance.

use std::fs;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use haven_common::config::HavenConfig;
use haven_gateway::{assemble, routes};

const EN_CLEAN: &str = "Contact Ada Example at ada@example.invalid about the filing.";
const FR_CLEAN: &str =
    "Ecrivez a Marie Dupont, courriel marie@example.invalid, au sujet du dossier.";
const EN_PHONE: &str = "Call +1 415 555 2671 about the filing. Email ada@example.invalid.";
const FR_PHONE: &str =
    "Appelez le +33 6 12 34 56 78 au sujet du dossier. Courriel marie@example.invalid.";

fn config(
    root: &Path,
    mirror: &Path,
    min_confidence: f32,
    steward_token: Option<&str>,
) -> HavenConfig {
    let token = steward_token
        .map(|t| format!("\nsteward_token = {t:?}"))
        .unwrap_or_default();
    let raw = format!(
        "[server]\nbind = \"127.0.0.1\"\nrest_port = 8090\nproxy_port = 8787\ntoken = \"test-token\"\n\
         [workspace]\nroot = {:?}\n\
         [matter]\nid = \"matter-a\"\n\
         [mirror]\nroot = {:?}\nmin_confidence = {}{}\n",
        root,
        mirror,
        min_confidence,
        token,
    );
    toml::from_str(&raw).expect("config parses")
}

fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if !root.exists() {
        return files;
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).expect("read mirror") {
            let entry = entry.expect("entry");
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).expect("metadata");
            assert!(
                !meta.file_type().is_symlink(),
                "mirror must not contain symlinks"
            );
            if meta.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn contents(root: &Path) -> Vec<String> {
    files_under(root)
        .iter()
        .map(|p| fs::read_to_string(p).expect("mirror text"))
        .collect()
}

fn post(body: serde_json::Value, path: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", "Bearer test-token")
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::from(body.to_string())).expect("request")
}

fn get(path: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(path)
        .header("authorization", "Bearer test-token")
        .body(Body::empty())
        .expect("request")
}

async fn json_body(res: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json")
}

#[test]
fn unchanged_files_are_cached_and_only_changed_outputs_are_replaced() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    fs::create_dir_all(&source).expect("source");
    let en = source.join("English notes.txt");
    let fr = source.join("Notes francaises.md");
    fs::write(&en, EN_CLEAN).expect("en fixture");
    fs::write(&fr, FR_CLEAN).expect("fr fixture");

    let (state, _) =
        assemble(config(&source, &mirror, 0.5, Some("steward-secret"))).expect("assemble");
    let first = state.pipeline.build_mirror(&mirror).expect("first build");
    assert_eq!(
        first.mirrored_documents, 2,
        "both bilingual canaries mirror"
    );
    assert_eq!(first.changed_documents, 2);
    assert_eq!(first.unchanged_documents, 0);
    assert_eq!(first.quarantined_documents, 0);

    let before = contents(&mirror);
    assert!(before.iter().any(|text| text.contains("filing")));
    assert!(before.iter().any(|text| text.contains("dossier")));
    assert!(before.iter().all(|text| text.contains("<hvn:")));
    assert!(before.iter().all(
        |text| !text.contains("ada@example.invalid") && !text.contains("marie@example.invalid")
    ));
    let mtimes: Vec<_> = files_under(&mirror)
        .iter()
        .map(|p| fs::metadata(p).and_then(|m| m.modified()).expect("mtime"))
        .collect();

    // A second build with byte-identical sources: cache hits, no writes.
    let second = state.pipeline.build_mirror(&mirror).expect("second build");
    assert_eq!(second.unchanged_documents, 2);
    assert_eq!(second.changed_documents, 0);
    assert_eq!(second.mirrored_documents, 2);
    assert_eq!(
        contents(&mirror),
        before,
        "unchanged outputs must not be rewritten"
    );
    let after_mtimes: Vec<_> = files_under(&mirror)
        .iter()
        .map(|p| fs::metadata(p).and_then(|m| m.modified()).expect("mtime"))
        .collect();
    assert_eq!(
        mtimes, after_mtimes,
        "unchanged output mtimes must be stable"
    );

    // Change one source. Only that output is atomically replaced.
    fs::write(
        &en,
        "Contact Ada Example at ada@example.invalid about the appeal.",
    )
    .expect("changed en");
    let third = state.pipeline.build_mirror(&mirror).expect("third build");
    assert_eq!(third.changed_documents, 1);
    assert_eq!(third.unchanged_documents, 1);
    let after = contents(&mirror);
    assert_eq!(after.len(), 2);
    assert_ne!(after, before);
    assert!(after.iter().any(|text| text.contains("appeal")));
    assert!(after.iter().any(|text| text.contains("dossier")));
}

#[tokio::test]
async fn uncertain_and_failed_documents_are_quarantined_bilingual() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    fs::create_dir_all(&source).expect("source");
    // The 0.7 floor makes the 0.60-scored heuristic phone detections uncertain.
    fs::write(source.join("English call.txt"), EN_PHONE).expect("en phone");
    fs::write(source.join("Appel francais.txt"), FR_PHONE).expect("fr phone");
    // Invalid UTF-8 makes extraction fail outright.
    fs::write(source.join("Broken decode.txt"), b"\xff\xfe not utf-8").expect("broken");

    let (state, _) =
        assemble(config(&source, &mirror, 0.7, Some("steward-secret"))).expect("assemble");
    let report = state.pipeline.build_mirror(&mirror).expect("build");
    assert_eq!(report.quarantined_documents, 3);
    assert_eq!(report.mirrored_documents, 0);
    assert!(
        files_under(&mirror).is_empty(),
        "quarantined docs must be absent"
    );

    let router = routes::router(state);
    let res = router
        .clone()
        .oneshot(get("/v1/mirror/status"))
        .await
        .expect("status");
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    let docs = body["documents"].as_array().expect("documents array");
    assert_eq!(docs.len(), 3);
    assert!(docs.iter().all(|d| d["quarantined"] == true));
    let reasons: Vec<String> = docs
        .iter()
        .map(|d| d["review"]["reason"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(reasons.iter().any(|r| r.contains("extraction_failed")));
    assert!(reasons
        .iter()
        .any(|r| r.contains("detection_low_confidence")));

    let rendered = body.to_string();
    for leaked in [
        "English call.txt",
        "Appel francais.txt",
        "Broken decode.txt",
        "ada@example.invalid",
        "marie@example.invalid",
        "trusted-source",
    ] {
        assert!(!rendered.contains(leaked), "status leaks {leaked:?}");
    }
}

#[tokio::test]
async fn quarantine_survives_restart_and_needs_an_authenticated_steward() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    fs::create_dir_all(&source).expect("source");
    fs::write(source.join("English call.txt"), EN_PHONE).expect("en phone");
    fs::write(source.join("Notes francaises.md"), FR_CLEAN).expect("fr clean");

    let cfg = config(&source, &mirror, 0.7, Some("steward-secret"));
    let (first, _) = assemble(cfg.clone()).expect("first assemble");
    let report = first.pipeline.build_mirror(&mirror).expect("first build");
    assert_eq!(report.quarantined_documents, 1);
    assert_eq!(report.mirrored_documents, 1);
    assert_eq!(files_under(&mirror).len(), 1);
    let doc_id = first
        .pipeline
        .mirror_state()
        .expect("state")
        .documents
        .values()
        .find(|d| d.quarantined())
        .expect("quarantined doc")
        .doc_id
        .clone();

    // Restart: a fresh assembly replays trusted state; the doc stays absent.
    let (second, _) = assemble(cfg.clone()).expect("restart assemble");
    let after_restart = second.pipeline.build_mirror(&mirror).expect("rebuild");
    assert_eq!(after_restart.quarantined_documents, 1);
    assert_eq!(after_restart.unchanged_documents, 2);
    assert_eq!(files_under(&mirror).len(), 1);
    assert!(second.pipeline.mirror_state().expect("state").documents[&doc_id].quarantined());

    let router = routes::router(second);
    let clear_uri = format!("/v1/mirror/quarantine/{doc_id}/clear");
    let actor = serde_json::json!({ "actor": "steward-1" });

    // Missing / wrong credential or a non-UI surface all fail closed.
    for headers in [
        vec![("x-haven-surface", "ui")],
        vec![("x-haven-surface", "ui"), ("x-haven-steward", "wrong")],
        vec![
            ("x-haven-surface", "agent"),
            ("x-haven-steward", "steward-secret"),
        ],
    ] {
        let res = router
            .clone()
            .oneshot(post(actor.clone(), &clear_uri, &headers))
            .await
            .expect("refused clearance");
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }
    assert_eq!(files_under(&mirror).len(), 1);

    let headers = [
        ("x-haven-surface", "ui"),
        ("x-haven-steward", "steward-secret"),
    ];
    let res = router
        .clone()
        .oneshot(post(actor, &clear_uri, &headers))
        .await
        .expect("clearance");
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert_eq!(body["cleared"], true);
    assert_eq!(
        files_under(&mirror).len(),
        2,
        "cleared doc is published at once"
    );

    // A further restart keeps it published and records the decision.
    let (third, _) = assemble(cfg).expect("third assemble");
    let final_report = third.pipeline.build_mirror(&mirror).expect("final build");
    assert_eq!(final_report.quarantined_documents, 0);
    assert_eq!(final_report.mirrored_documents, 2);
    let cleared = third.pipeline.mirror_state().expect("state").documents[&doc_id].clone();
    assert!(!cleared.quarantined());
    assert!(matches!(
        cleared.review,
        haven_pipeline::ReviewState::Cleared { .. }
    ));

    let audit = haven_pipeline::orchestrator::lock(&third.pipeline.audit)
        .records()
        .expect("audit");
    let entry = audit
        .iter()
        .find(|r| r.action == "quarantine_clear")
        .expect("clearance audited");
    assert_eq!(entry.actor, "steward-1", "clearance is attributable");
    let payload = serde_json::to_string(&entry.payload).expect("payload");
    assert!(!payload.contains("English call.txt"));
    assert!(!payload.contains("ada@example.invalid"));
}

#[test]
fn clearance_is_refused_when_no_steward_credential_is_configured() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    fs::create_dir_all(&source).expect("source");
    fs::write(source.join("Appel francais.txt"), FR_PHONE).expect("fr phone");

    let (state, _) = assemble(config(&source, &mirror, 0.7, None)).expect("assemble");
    state.pipeline.build_mirror(&mirror).expect("build");
    let doc_id = state
        .pipeline
        .mirror_state()
        .expect("state")
        .documents
        .keys()
        .next()
        .expect("doc")
        .clone();
    // The pipeline method itself is credential-agnostic; the route guard is
    // what fails closed when no steward credential is configured.
    let router = routes::router(state);
    let uri = format!("/v1/mirror/quarantine/{doc_id}/clear");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let res = rt.block_on(async {
        router
            .oneshot(post(
                serde_json::json!({ "actor": "steward-1" }),
                &uri,
                &[("x-haven-surface", "ui"), ("x-haven-steward", "anything")],
            ))
            .await
            .expect("refused")
    });
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(files_under(&mirror).len(), 0);
}
