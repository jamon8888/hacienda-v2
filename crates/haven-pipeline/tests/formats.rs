//! HCV2-13 integration tests (issue #14): spreadsheet, presentation,
//! email and HTML extraction through the real xberg engine, screened
//! before mirror output.
//!
//! Golden path: every committed synthetic fixture mirrors as
//! pseudonymized Markdown with no attachment/header names, no HTML
//! metadata or comments, and embedded images as withheld stubs.
//! Adversarial path: malformed/hostile files and unsupported containers
//! fail closed into quarantine with a steward-facing reason and never
//! appear in the mirror tree.
//!
//! Feature-gated: the xberg engine ships behind the `xberg` cargo feature.

#![cfg(feature = "xberg")]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use haven_pipeline::mirror_state::ReviewState;
use haven_pipeline::store::DocumentStore;
use haven_pipeline::{
    FactStore, LoggingReindexer, Pipeline, RulePacks, XbergExtractor, IMAGE_STUB,
};
use haven_vault::audit::AuditLog;
use haven_vault::manifest::ManifestStore;
use haven_vault::namespace::NamespaceStore;
use haven_vault::PlainCipher;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn pipeline(root: &Path) -> Pipeline {
    let cipher = || -> Box<dyn haven_vault::Cipher> { Box::new(PlainCipher) };
    let ns_store = Arc::new(NamespaceStore::new(
        &root.join(".haven").join("namespaces"),
        cipher(),
    ));
    let ns = ns_store.open("", String::new()).expect("namespace opens");
    Pipeline {
        store: DocumentStore::with_extractor(root, Arc::new(XbergExtractor)),
        manifests: Arc::new(ManifestStore::new(
            &root.join(".haven").join("manifests"),
            cipher(),
        )),
        detector: Arc::new(RulePacks::new().expect("rule packs")),
        reindexer: Arc::new(LoggingReindexer),
        facts: Arc::new(FactStore::open(root.join(".haven").join("facts"), 800).expect("facts")),
        audit: Arc::new(Mutex::new(
            AuditLog::open(&root.join(".haven").join("audit.jsonl")).expect("audit"),
        )),
        ns: Arc::new(Mutex::new(ns)),
        ns_store,
        session: "default".to_string(),
        mirror_min_confidence: 0.0,
    }
}

fn files_under(root: &Path) -> Vec<PathBuf> {
    if !root.exists() {
        return Vec::new();
    }
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).expect("read mirror") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

#[test]
fn golden_fixtures_mirror_screened_and_pseudonymized() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    let matter = source.join("Dupont Matter");
    fs::create_dir_all(&matter).expect("matter dir");
    fs::copy(fixture("sample.pptx"), matter.join("Revue Dupont.pptx")).expect("pptx fixture");
    fs::copy(fixture("sample.eml"), matter.join("rib-jean-dupont.eml")).expect("eml fixture");
    fs::copy(fixture("sample.html"), matter.join("Note Dupont.html")).expect("html fixture");
    fs::copy(fixture("sample.xlsx"), matter.join("Dettes Dupont.xlsx")).expect("xlsx fixture");
    fs::copy(
        fixture("sample_with_image.xlsx"),
        matter.join("creances.xlsx"),
    )
    .expect("xlsx+image fixture");

    let pipe = pipeline(&source);
    let report = pipe.build_mirror(&mirror).expect("build mirror");
    assert_eq!(report.mirrored_documents, 5, "all golden fixtures mirror");
    assert_eq!(report.quarantined_documents, 0);
    assert_eq!(report.withheld_images, 0);

    let paths = files_under(&mirror);
    assert_eq!(paths.len(), 5);
    let mut any_image_stub = false;
    for path in &paths {
        let rendered = path.to_string_lossy();
        for leaked in [
            "Dupont",
            "rib",
            "Revue",
            "Dettes",
            ".pptx",
            ".eml",
            ".html",
            ".xlsx",
            "trusted-source",
        ] {
            assert!(
                !rendered.contains(leaked),
                "mirror path leaks {leaked:?}: {rendered}"
            );
        }
        assert_eq!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("md"),
            "mirror files are Markdown: {rendered}"
        );
        let contents = fs::read_to_string(path).expect("mirror text");
        if contents.contains(IMAGE_STUB) {
            any_image_stub = true;
        }
        for leaked in [
            "data:image",
            "data:application",
            "cid:",
            "photo-passeport",
            "rib-jean-dupont",
            "Message-ID",
            "abc123@example.fr",
            "jean.dupont@example.fr",
            "claire.martin@example.fr",
            "HAVENFAKE",
            "JVBERi0xLjQ",
            "<script",
            "<meta",
            "mot de passe vault",
            "base64",
        ] {
            assert!(
                !contents.contains(leaked),
                "mirror content leaks {leaked:?}: {contents}"
            );
        }
    }
    assert!(
        any_image_stub,
        "embedded images must surface as withheld stubs, not vanish silently"
    );
}

#[test]
fn hostile_and_unsupported_fail_closed_into_quarantine() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = temp.path().join("trusted-source");
    let mirror = temp.path().join("agent-mirror");
    let matter = source.join("Dupont Matter");
    fs::create_dir_all(&matter).expect("matter dir");
    fs::copy(fixture("hostile.xlsx"), matter.join("bad.xlsx")).expect("hostile xlsx");
    fs::copy(fixture("hostile.pptx"), matter.join("bad.pptx")).expect("hostile pptx");
    fs::copy(fixture("hostile.eml"), matter.join("bad.eml")).expect("hostile eml");
    fs::write(matter.join("payload.bin"), b"\x7fELF hostile bytes").expect("bin fixture");
    fs::write(matter.join("archive.zip"), b"PK\x03\x04 hostile zip").expect("zip fixture");

    let pipe = pipeline(&source);
    let report = pipe.build_mirror(&mirror).expect("build mirror");
    assert_eq!(report.mirrored_documents, 0);
    assert_eq!(report.quarantined_documents, 5);

    let paths = files_under(&mirror);
    assert!(
        paths.is_empty(),
        "quarantined files must never reach the mirror: {paths:?}"
    );

    let state = pipe.mirror_state().expect("mirror state");
    let reasons: BTreeMap<&str, usize> = {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for doc in state.documents.values() {
            if let ReviewState::Pending { reason } = &doc.review {
                *counts.entry(reason.as_str()).or_default() += 1;
            }
        }
        counts
    };
    // Corrupt zip containers fail extraction; the binary .eml is
    // text-sniffed by the engine and emptied by mirror screening, so it
    // quarantines as extraction_low_confidence; .bin/.zip are refused
    // as unsupported containers before extraction is attempted.
    assert_eq!(reasons.get("extraction_failed"), Some(&2), "{reasons:?}");
    assert_eq!(
        reasons.get("extraction_low_confidence"),
        Some(&1),
        "{reasons:?}"
    );
    assert_eq!(reasons.get("unsupported_format"), Some(&2), "{reasons:?}");
}
