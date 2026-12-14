//! HAVEN gateway library: REST/UI surface, LLM proxy surface and the
//! assembly that wires config -> vault -> pipeline -> routers. `main.rs`
//! is a thin binary over this crate so integration tests can build the
//! exact same stack.

pub mod proxy;
pub mod routes;
pub mod state;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tracing::warn;

use haven_common::config::{DetectionEngine, ExtractionEngine, HavenConfig};
use haven_common::error::{HavenError, Result};
use haven_pipeline::store::{Extractor, TextExtractor};
use haven_pipeline::{Detector, DocumentStore, LexiconDetector, Pipeline};
use haven_vault::audit::AuditLog;
use haven_vault::crypto::{Cipher, PlainCipher, XChaChaCipher};
use haven_vault::manifest::ManifestStore;
use haven_vault::namespace::NamespaceStore;
use haven_vault::LexiconStore;

use state::{build_searcher, AppState, Shared};

/// Wire the whole stack from a config. A missing `HAVEN_PASSPHRASE` falls
/// back to a marked-plaintext dev cipher and warns (never silently).
pub fn assemble(config: HavenConfig) -> Result<(Shared, String)> {
    // Trust boundaries first (PRD chapter 8): refuse to start on a
    // non-loopback bind unless deliberately overridden.
    config.validate()?;
    let root = config.workspace.root.clone();

    let passphrase = std::env::var("HAVEN_PASSPHRASE")
        .ok()
        .filter(|p| !p.is_empty());
    if passphrase.is_none() {
        warn!("HAVEN_PASSPHRASE unset: vault manifests and namespaces are written in marked plaintext (dev mode)");
    }
    // Manifest and namespace stores share one key derivation but hold their
    // own cipher instance; neither can observe the other's plaintext path.
    let cipher = || -> Box<dyn Cipher> {
        match &passphrase {
            Some(p) => Box::new(XChaChaCipher::from_passphrase(p, b"haven-vault-salt-v1")),
            None => Box::new(PlainCipher),
        }
    };

    let audit = AuditLog::open(&root.join(".haven").join("audit.jsonl"))?;
    let manifests = Arc::new(ManifestStore::new(
        &root.join(".haven").join("manifests"),
        cipher(),
    ));
    let ns_store = Arc::new(NamespaceStore::new(
        &root.join(".haven").join("namespaces"),
        cipher(),
    ));
    let matter = config.matter.id.clone().unwrap_or_default();
    // An unconfigured matter keeps legacy tokens for compatibility. A named
    // matter gets a fresh nonce only on first open; every restart replays the
    // persisted one instead.
    let nonce = if matter.is_empty() {
        String::new()
    } else {
        haven_vault::fresh_nonce()
    };
    let ns = ns_store.open(&matter, nonce)?;
    let session = if matter.is_empty() {
        "default".to_string()
    } else {
        matter.clone()
    };
    // Detection stack (PRD chapter 5.2): rule packs by default; the rules
    // + neural ensemble activates with the GLiNER ONNX backend, which needs
    // both a model directory and the `gliner` cargo feature - otherwise the
    // assembly refuses rather than degrading silently.
    let base_detector: Arc<dyn Detector> = match config.detection.engine {
        DetectionEngine::Rules => Arc::new(haven_pipeline::RulePacks::new()?),
        DetectionEngine::Gliner => {
            let model_dir = config.detection.model_path.as_deref().ok_or_else(|| {
                HavenError::Config(
                    "detection engine \"gliner\" requires [detection] model_path \
                     (a directory with model.onnx, tokenizer.json, gliner_config.json)"
                        .into(),
                )
            })?;
            #[cfg(feature = "gliner")]
            {
                let gliner = haven_pipeline::GlinerDetector::new(
                    Box::new(haven_pipeline::OnnxGliner::open(std::path::Path::new(
                        model_dir,
                    ))?),
                    config.detection.threshold,
                );
                Arc::new(haven_pipeline::EnsembleDetector::new(Box::new(gliner))?)
            }
            #[cfg(not(feature = "gliner"))]
            {
                let _ = model_dir;
                return Err(HavenError::Config(
                    "detection engine \"gliner\" requires building the gateway with --features gliner"
                        .into(),
                ));
            }
        }
    };
    let lexicon = Arc::new(LexiconStore::open(
        &root.join(".haven").join("lexicon"),
        &matter,
        cipher(),
    )?);
    let detector: Arc<dyn Detector> =
        Arc::new(LexiconDetector::new(base_detector, lexicon.clone()));

    // Extraction engine (xberg seam): the in-tree text engine ships
    // always; the real engine (kreuzberg 4.10.x) arrives behind the
    // `xberg` cargo feature, and asking for it without the feature
    // refuses to assemble rather than pretending.
    let extractor: Arc<dyn Extractor> = match config.extraction.engine {
        ExtractionEngine::Text => Arc::new(TextExtractor),
        #[cfg(feature = "xberg")]
        ExtractionEngine::Xberg => Arc::new(haven_pipeline::XbergExtractor),
        #[cfg(not(feature = "xberg"))]
        ExtractionEngine::Xberg => {
            return Err(HavenError::Config(
                "extraction engine \"xberg\" requires building the gateway with the `xberg` cargo feature (kreuzberg 4.10.x)".into(),
            ));
        }
    };

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(
            config
                .upstream
                .timeout_secs
                .max(config.search.timeout_secs)
                .max(1),
        ))
        .build()
        .map_err(|e| HavenError::Config(format!("http client: {e}")))?;

    // Search reader: local Qwen GGUF index (default), legacy sidecar, none.
    let (search, reindexer) = build_searcher(&config, &root)?;

    // Fact ledger for /v1/facts + /v1/ask (ADR-10): the Query-1 contract
    // re-implemented HAVEN-side, fed with clean-text passages at ingest.
    let facts = Arc::new(haven_pipeline::facts::FactStore::open(
        root.join(".haven").join("facts"),
        config.search.passage_chars,
    )?);

    let pipeline = Arc::new(Pipeline {
        store: DocumentStore::with_extractor(&root, extractor),
        manifests: manifests.clone(),
        detector,
        reindexer,
        facts,
        audit: Arc::new(Mutex::new(audit)),
        ns: Arc::new(Mutex::new(ns)),
        ns_store: ns_store.clone(),
        session,
    });

    let token = match &config.server.token {
        Some(t) => t.clone(),
        None => {
            let seed = format!(
                "{}|{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let t = hex::encode(Sha256::digest(seed.as_bytes()))[..24].to_string();
            eprintln!("HAVEN: generated REST bearer token (one-time print): {t}");
            t
        }
    };

    Ok((
        Arc::new(AppState {
            config,
            token: token.clone(),
            http,
            pipeline,
            lexicon,
            search,
        }),
        token,
    ))
}
