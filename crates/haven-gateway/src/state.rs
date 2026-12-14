//! Shared application state for both surfaces, plus the search-reader
//! dispatch behind `/v1/search`.

use std::sync::Arc;

use haven_common::config::{HavenConfig, SearchBackend, SearchConfig};
use haven_common::error::{HavenError, Result};
use haven_pipeline::qwen::QwenIndex;
use haven_pipeline::Pipeline;
use haven_vault::LexiconStore;
use serde_json::Value;

pub struct AppState {
    pub config: HavenConfig,
    /// Bearer token guarding the REST surface (loopback-only bind is the
    /// primary boundary; this is defense in depth).
    pub token: String,
    pub http: reqwest::Client,
    pub pipeline: Arc<Pipeline>,
    /// Matter-scoped encrypted steward vocabulary shared with the detector.
    pub lexicon: Arc<LexiconStore>,
    /// Search reader: local Qwen GGUF index, legacy sidecar, or none.
    pub search: Searcher,
}

pub type Shared = Arc<AppState>;

/// Which backend answers `/v1/search` (registered PRD deviation: the local
/// Qwen GGUF index is the default reader; the xerj sidecar stays available
/// as `backend = "sidecar"`).
pub enum Searcher {
    Sidecar,
    Local(Arc<QwenIndex>),
    None,
}

impl Searcher {
    pub fn name(&self) -> &'static str {
        match self {
            Searcher::Local(_) => "local-qwen",
            Searcher::Sidecar => "sidecar",
            Searcher::None => "none",
        }
    }

    pub async fn search(
        &self,
        http: &reqwest::Client,
        cfg: &SearchConfig,
        query: &str,
        k: usize,
    ) -> Result<Value> {
        match self {
            Searcher::Local(idx) => idx.search(http, cfg, query, k).await,
            Searcher::Sidecar => haven_pipeline::xerj::search(http, cfg, query, k).await,
            Searcher::None => Err(HavenError::Upstream("no search index configured".into())),
        }
    }
}

/// Build the reader and its reindexer half from config (the two must agree:
/// pushes go to the same engine `/v1/search` reads from).
pub fn build_searcher(
    config: &HavenConfig,
    root: &std::path::Path,
) -> Result<(Searcher, Arc<dyn haven_pipeline::Reindexer>)> {
    match config.search.resolved_backend() {
        SearchBackend::Local => {
            let index = Arc::new(QwenIndex::open(
                root.join(".haven").join("index"),
                config.search.clone(),
            )?);
            Ok((Searcher::Local(index.clone()), index))
        }
        SearchBackend::Sidecar => {
            let url = config.search.base_url.clone().ok_or_else(|| {
                HavenError::Config("search backend \"sidecar\" requires base_url".into())
            })?;
            Ok((
                Searcher::Sidecar,
                Arc::new(haven_pipeline::xerj::XerjClient::start(
                    url,
                    config.search.clone(),
                )),
            ))
        }
        SearchBackend::None => {
            tracing::warn!("search disabled: /v1/search answers 503, reindex requests are logged");
            Ok((Searcher::None, Arc::new(haven_pipeline::LoggingReindexer)))
        }
    }
}
