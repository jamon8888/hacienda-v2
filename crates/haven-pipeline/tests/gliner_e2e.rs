//! End-to-end test against the REAL GLiNER ONNX model. Feature-gated and
//! ignored by default: needs a model directory (model.onnx + tokenizer.json
//! + gliner_config.json) and libonnxruntime via ORT_DYLIB_PATH.
//!
//! Run (--test-threads=1 keeps one 1.1 GiB session alive at a time):
//!      ORT_DYLIB_PATH=.../libonnxruntime.so HAVEN_GLINER_MODEL=.../gliner \
//!      cargo test -p haven-pipeline --features gliner -- --ignored --test-threads=1
//!
//! Note: GLiNER labels compete through the shared encoder prompt - the
//! tests use label sets validated against the FP32 checkpoint (see
//! scripts/probe_gliner_run.py); adding labels can LOWER an unrelated
//! label's confidence below the threshold.
#![cfg(feature = "gliner")]

use std::path::PathBuf;

use haven_pipeline::gliner::SpanSource;
use haven_pipeline::OnnxGliner;

fn model_dir() -> PathBuf {
    std::env::var("HAVEN_GLINER_MODEL")
        .unwrap_or_else(|_| "/home/z/my-project/models/gliner".to_string())
        .into()
}

#[test]
#[ignore = "requires HAVEN_GLINER_MODEL (model.onnx + tokenizer.json) and ORT_DYLIB_PATH"]
fn onnx_gliner_detects_english_pii() {
    let src = OnnxGliner::open(&model_dir()).expect("open model dir");
    let text = "Mail ada@example.invalid from Marie Dupont.";
    let spans = src
        .spans(text, &["email", "person"], 0.5)
        .expect("spans");
    let slices: Vec<&str> = spans.iter().map(|s| &text[s.start..s.end]).collect();
    assert!(
        slices.iter().any(|s| s.contains("ada@example.invalid")),
        "email missed: {slices:?}"
    );
    assert!(
        slices.iter().any(|s| s.contains("Marie Dupont")),
        "person missed: {slices:?}"
    );
}

#[test]
#[ignore = "same requirements"]
fn onnx_gliner_detects_french_pii() {
    let src = OnnxGliner::open(&model_dir()).expect("open model dir");
    let text = "Marie Dupont habite 12 rue de Lyon et son IBAN est FR76 3000 6000 0112 3456 7890 189.";
    let spans = src
        .spans(text, &["person", "address", "iban"], 0.5)
        .expect("spans");
    let slices: Vec<String> = spans
        .iter()
        .map(|s| text[s.start..s.end].to_string())
        .collect();
    assert!(
        slices.iter().any(|s| s.contains("Marie Dupont")),
        "person missed: {slices:?}"
    );
    assert!(
        slices.iter().any(|s| s.contains("FR76")),
        "iban missed: {slices:?}"
    );
    assert!(
        slices.iter().any(|s| s.contains("12 rue de Lyon")),
        "address missed: {slices:?}"
    );
}
