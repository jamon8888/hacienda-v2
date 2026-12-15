//! The M1 pipeline core (PRD chapters 5 and 6): detectors, tokenizer,
//! document store and the orchestration that ties extraction results to
//! gaze-style tokenization, manifests, audit and delta reindexing.
//!
//! Engine seams (replaced in M1/M2 by the real crates, without touching
//! call sites):
//! - [`detector::Detector`] <- anno + GLiNER (in-process ONNX);
//!   [`gliner`] carries the neural contract, [`detector::EnsembleDetector`]
//!   the rules + neural fusion, and [`gliner_onnx::OnnxGliner`] the real
//!   ONNX backend behind the `gliner` feature
//! - [`store::Extractor`] <- xberg 1.5.x (github.com/xberg-io/xberg, pure
//!   Rust, native-first PDF text layer) behind the `xberg` feature;
//!   [`xberg`] carries the adapter, the in-tree `TextExtractor` ships
//!   without it
//! - [`reindexer::Reindexer`] <- local Qwen GGUF index ([`qwen`]) or the
//!   real xerj sidecar ([`xerj`]: ES-compatible hybrid BM25 + kNN + RRF
//!   over article-aware passages, [`legal`]); the Query-1 fact/ask
//!   contract is re-implemented HAVEN-side ([`facts`], ADR-10) so the
//!   proprietary model bundle stays out without forking xerj

pub mod detector;
pub mod facts;
pub mod gliner;
#[cfg(feature = "gliner")]
pub mod gliner_onnx;
pub mod legal;
pub mod mirror_state;
pub mod orchestrator;
pub mod qwen;
pub mod reindexer;
pub mod sanitize;
pub mod store;
pub mod tokenizer;
#[cfg(feature = "xberg")]
pub mod xberg;
pub mod xerj;

pub use detector::{
    iban_valid, resolve_with_manual_priority, Detector, EnsembleDetector, RulePacks,
};
pub use facts::{AnswerStatus, Fact, FactStore};
pub use gliner::{GlinerDetector, GlinerSpan, SpanSource};
#[cfg(feature = "gliner")]
pub use gliner_onnx::OnnxGliner;
pub use mirror_state::{
    MirrorDocumentState, MirrorState, MirrorStateStore, ReviewState, StageState, StageStatus,
};
pub use orchestrator::{now_millis, Pipeline};
pub use qwen::QwenIndex;
pub use reindexer::{LoggingReindexer, Reindexer};
pub use sanitize::{is_unsupported_document, screen, ATTACHMENT_STUB, IMAGE_STUB};
pub use store::{DocumentRecord, DocumentStore, Extractor, RawDoc, TextExtractor};
pub use tokenizer::{restore, restore_checked, tokenize, CleanDoc};
#[cfg(feature = "xberg")]
pub use xberg::XbergExtractor;
