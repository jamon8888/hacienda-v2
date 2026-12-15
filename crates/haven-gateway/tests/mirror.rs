//! HCV2-10 integration tests: the isolated agent mirror (issue #11).
//!
//! What this file proves: the mirror tree is physically separate from the
//! trusted source and its `.haven` vault, every path component is
//! pseudonymized, images survive only as withheld stubs, symlink escapes
//! are refused at startup and skipped during the build, and the REST
//! surface answers with counts only - never original paths or source
//! contents.
//!
//! Confinement boundary (stated precisely): these tests cover the
//! Hacienda layer. Whether an agent *account* can additionally be denied
//! reads of the trusted source tree is proven only by the Codex probe
//! evidence (`docs/evidence/codex-desktop-policy-probe.md`) under a
//! human-configured user-level permission profile; HCV2-02 (Windows half,
//! managed requirements) and HCV2-05 (policy gates) remain open, so no
//! test here claims the account cannot read the originals.

use std::fs;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt; // oneshot

use haven_common::config::HavenConfig;
use haven_gateway::{assemble, routes};

fn config(source: &Path, mirror: &Path) -> HavenConfig {
    config_with(source, Some(mirror), None, None)
}

/// Config with the optional bearer token and extraction engine that the
/// route tests (and the Word fixtures behind the `xberg` feature) need.
fn config_with(
    source: &Path,
    mirror: Option<&Path>,
    token: Option<&str>,
    engine: Option<&str>,
) -> HavenConfig {
    let token_line = token.map(|t| format!("token = {t:?}")).unwrap_or_default();
    let mut raw = format!(
        "[server]\nbind = \"127.0.0.1\"\nrest_port = 8090\nproxy_port = 8787\n{token_line}\n\
         [workspace]\nroot = {:?}\n",
        source
    );
    if let Some(engine) = engine {
        raw.push_str(&format!("\n[extraction]\nengine = {engine:?}\n"));
    }
    if let Some(mirror) = mirror {
        raw.push_str(&format!("\n[mirror]\nroot = {mirror:?}\n"));
    }
    toml::from_str(&raw).expect("config parses")
}

fn post(uri: &str, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method("POST").uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder.body(Body::empty()).expect("request")
}

async fn json_body(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json body")
}

fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).expect("read mirror") {
            let entry = entry.expect("entry");
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).expect("metadata");
            if meta.file_type().is_symlink() {
                panic!("mirror must not contain symlinks");
            } else if meta.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

#[test]
fn mirror_contains_only_pseudonymized_text_and_withheld_image_stubs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    let matter_dir = source.join("Ada Client");
    fs::create_dir_all(&matter_dir).expect("matter dir");
    fs::write(
        matter_dir.join("Client notes.txt"),
        "Contact ada@example.invalid about the filing.",
    )
    .expect("text fixture");
    fs::write(matter_dir.join("evidence.png"), b"synthetic-image-bytes").expect("image fixture");
    let outside = temp.path().join("outside.txt");
    fs::write(&outside, "secret@example.invalid").expect("outside fixture");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, matter_dir.join("linked.txt")).expect("symlink");

    let (state, _) = assemble(config(&source, &mirror)).expect("assemble");
    let report = state.pipeline.build_mirror(&mirror).expect("build mirror");
    assert_eq!(report.mirrored_documents, 1);
    assert_eq!(report.withheld_images, 1);

    let paths = files_under(&mirror);
    assert_eq!(paths.len(), 2);
    assert!(paths
        .iter()
        .all(|p| !p.to_string_lossy().contains("Ada Client")));
    let contents: Vec<String> = paths
        .iter()
        .map(|path| fs::read_to_string(path).expect("mirror text"))
        .collect();
    assert!(contents.iter().any(|text| text.contains("filing")));
    assert!(contents.iter().any(|text| text.contains("<Email_")));
    assert!(contents
        .iter()
        .all(|text| !text.contains("ada@example.invalid")));
    assert!(contents
        .iter()
        .any(|text| text == "[Image content withheld by Hacienda.]\n"));
    assert!(contents
        .iter()
        .all(|text| !text.contains("synthetic-image-bytes")));
}

#[test]
fn startup_rejects_mirror_inside_trusted_source() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    fs::create_dir_all(&source).expect("source");
    let mirror = source.join("agent-mirror");
    let err = assemble(config(&source, &mirror))
        .err()
        .expect("overlapping mirror refused");
    assert!(err.to_string().contains("mirror root must be separate"));
}

#[cfg(unix)]
#[test]
fn startup_rejects_symlink_from_mirror_into_vault() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    fs::create_dir_all(source.join(".haven/keys")).expect("vault");
    fs::create_dir_all(&mirror).expect("mirror");
    std::os::unix::fs::symlink(source.join(".haven"), mirror.join("vault-link"))
        .expect("vault symlink");
    let err = assemble(config(&source, &mirror))
        .err()
        .expect("symlink escape refused");
    assert!(err.to_string().contains("symbolic link"));
}

#[test]
fn every_mirror_path_component_is_pseudonymized() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    let matter = source.join("Ada Client").join("Smith v. Jones");
    fs::create_dir_all(&matter).expect("nested matter dir");
    fs::write(
        matter.join("Engagement letter.txt"),
        "Write to ada@example.invalid about the Smith matter.",
    )
    .expect("text fixture");
    fs::write(matter.join("evidence.png"), b"\x89PNG synthetic bytes").expect("image fixture");

    let (state, _) = assemble(config(&source, &mirror)).expect("assemble");
    state.pipeline.build_mirror(&mirror).expect("build mirror");

    let paths = files_under(&mirror);
    assert_eq!(paths.len(), 2, "one pseudonymized document plus one stub");
    let originals = [
        "Ada Client",
        "Smith v. Jones",
        "Engagement letter",
        "evidence",
        ".txt",
        ".png",
        "trusted-source",
    ];
    for path in &paths {
        let rendered = path.to_string_lossy();
        for original in originals {
            assert!(
                !rendered.contains(original),
                "mirror path leaks {original:?}: {rendered}"
            );
        }
        assert_eq!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("md"),
            "mirror files are Markdown: {rendered}"
        );
    }
    assert!(
        paths
            .iter()
            .any(|path| path.to_string_lossy().contains("/dir-")),
        "directories are pseudonymized too: {paths:?}"
    );
    for path in &paths {
        let contents = fs::read_to_string(path).expect("mirror text");
        assert!(
            !contents.contains(&source.to_string_lossy().to_string()),
            "mirror content must not embed the trusted source path"
        );
        for original in ["Engagement letter", "evidence.png"] {
            assert!(
                !contents.contains(original),
                "mirror content leaks {original:?}"
            );
        }
    }
}

#[tokio::test]
async fn mirror_build_route_reports_counts_without_source_details() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    let matter = source.join("Ada Client");
    fs::create_dir_all(&matter).expect("matter dir");
    fs::write(
        matter.join("Client notes.txt"),
        "Contact ada@example.invalid about the filing.",
    )
    .expect("text fixture");
    fs::write(matter.join("evidence.png"), b"synthetic-image-bytes").expect("image fixture");

    let (state, _token) = assemble(config_with(
        &source,
        Some(&mirror),
        Some("test-token"),
        None,
    ))
    .expect("assemble");
    let router = routes::router(state);

    let res = router
        .clone()
        .oneshot(post("/v1/mirror/build", None))
        .await
        .expect("unauthenticated build");
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    let res = router
        .oneshot(post("/v1/mirror/build", Some("test-token")))
        .await
        .expect("build");
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert_eq!(body["mirrored_documents"], 1);
    assert_eq!(body["withheld_images"], 1);
    assert_eq!(body["mirror_ready"], true);

    let rendered = body.to_string();
    for leaked in [
        source.to_string_lossy().to_string(),
        "Ada Client".to_string(),
        "Client notes.txt".to_string(),
        "evidence.png".to_string(),
        "ada@example.invalid".to_string(),
        "synthetic-image-bytes".to_string(),
    ] {
        assert!(
            !rendered.contains(&leaked),
            "route response leaks {leaked:?}: {rendered}"
        );
    }
}

#[tokio::test]
async fn mirror_build_route_without_configured_root_fails_closed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    fs::create_dir_all(source.join("Ada Client")).expect("matter dir");
    fs::write(
        source.join("Ada Client").join("Client notes.txt"),
        "Contact ada@example.invalid about the filing.",
    )
    .expect("text fixture");

    let (state, _token) =
        assemble(config_with(&source, None, Some("test-token"), None)).expect("assemble");
    let router = routes::router(state);
    let res = router
        .oneshot(post("/v1/mirror/build", Some("test-token")))
        .await
        .expect("unconfigured build");
    assert!(res.status().is_server_error());
    let body = json_body(res).await;
    let rendered = body.to_string();
    for leaked in [
        source.to_string_lossy().to_string(),
        "Ada Client".to_string(),
        "ada@example.invalid".to_string(),
    ] {
        assert!(
            !rendered.contains(&leaked),
            "error response leaks {leaked:?}: {rendered}"
        );
    }
}

/// Real Word round-trip: the committed synthetic fixture
/// (`haven-pipeline/tests/fixtures/sample.docx`, generated by the
/// `spikes/word-roundtrip` tooling) is mirrored through the real xberg
/// extraction engine as pseudonymized Markdown. Feature-gated because the
/// engine ships behind the `xberg` cargo feature.
#[cfg(feature = "xberg")]
#[test]
fn word_documents_mirror_as_pseudonymized_markdown() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../haven-pipeline/tests/fixtures/sample.docx");
    assert!(fixture.exists(), "synthetic docx fixture must exist");
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    let matter = source.join("Dupont Matter");
    fs::create_dir_all(&matter).expect("matter dir");
    fs::copy(&fixture, matter.join("Conventions.docx")).expect("docx fixture");

    let (state, _token) = assemble(config_with(&source, Some(&mirror), None, Some("xberg")))
        .expect("assemble with the xberg engine");
    let report = state.pipeline.build_mirror(&mirror).expect("build mirror");
    assert_eq!(report.mirrored_documents, 1);
    assert_eq!(report.withheld_images, 0);

    let paths = files_under(&mirror);
    assert_eq!(paths.len(), 1);
    let rendered = paths[0].to_string_lossy().to_string();
    assert!(
        !rendered.contains("Dupont"),
        "path leaks matter name: {rendered}"
    );
    assert!(
        !rendered.contains("Conventions.docx"),
        "path leaks file name: {rendered}"
    );
    let contents = fs::read_to_string(&paths[0]).expect("mirror text");
    assert!(
        contents.contains("Conventions de pseudonymisation") && contents.contains("HAVEN"),
        "Word content must reach the mirror as Markdown: {contents}"
    );
    assert!(
        !contents.contains("PK\u{3}\u{4}"),
        "raw OOXML package bytes must never reach the mirror"
    );
}
