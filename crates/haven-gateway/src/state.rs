//! Shared application state for both surfaces, plus the search-reader
//! dispatch behind `/v1/search`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use haven_common::config::{HavenConfig, SearchBackend, SearchConfig};
use haven_common::error::{HavenError, Result};
use haven_pipeline::qwen::QwenIndex;
use haven_pipeline::Pipeline;
use serde_json::Value;

pub struct AppState {
    pub config: HavenConfig,
    /// Bearer token guarding the REST surface (loopback-only bind is the
    /// primary boundary; this is defense in depth).
    pub token: String,
    pub http: reqwest::Client,
    pub pipeline: Arc<Pipeline>,
    /// Search reader: local Qwen GGUF index, legacy sidecar, or none.
    pub search: Searcher,
    /// Responses conversation state (HCV2-08): continuation chains via
    /// `previous_response_id` and tool-call pairing across turns.
    pub responses_conv: Arc<Mutex<ResponsesConversations>>,
}

pub type Shared = Arc<AppState>;

/// Responses conversation tracking (HCV2-08, wire contract): validates
/// `previous_response_id` continuation chains and tool-call/result pairing
/// across turns. State is in-memory for the gateway lifetime; a restart
/// starts cold (the first continuation after restart is accepted and
/// recorded, subsequent ones must chain through observed IDs).
#[derive(Debug, Default)]
pub struct ResponsesConversations {
    known_responses: HashSet<String>,
    tool_calls: HashMap<String, ToolCallRecord>,
}

#[derive(Debug, Clone)]
struct ToolCallRecord {
    response_id: Option<String>,
    completed: bool,
}

impl ResponsesConversations {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_response(&mut self, id: impl Into<String>) {
        self.known_responses.insert(id.into());
    }

    pub fn validate_continuation(
        &mut self,
        previous_id: Option<&str>,
    ) -> std::result::Result<(), HavenError> {
        let Some(prev) = previous_id else {
            return Ok(());
        };
        if self.known_responses.is_empty() {
            self.known_responses.insert(prev.to_string());
            return Ok(());
        }
        if self.known_responses.contains(prev) {
            Ok(())
        } else {
            Err(HavenError::PolicyDenied(
                "unknown previous_response_id continuation".into(),
            ))
        }
    }

    pub fn register_tool_call(&mut self, call_id: &str, response_id: Option<&str>) {
        self.tool_calls
            .entry(call_id.to_string())
            .or_insert(ToolCallRecord {
                response_id: response_id.map(str::to_string),
                completed: false,
            });
    }

    pub fn complete_tool_call(&mut self, call_id: &str) -> std::result::Result<(), HavenError> {
        match self.tool_calls.get_mut(call_id) {
            None => Err(HavenError::PolicyDenied(
                "function_call_output for unknown call_id".into(),
            )),
            Some(rec) if rec.completed => Err(HavenError::PolicyDenied(
                "duplicate function_call_output for call_id".into(),
            )),
            Some(rec) => {
                rec.completed = true;
                Ok(())
            }
        }
    }

    pub fn has_tool_call(&self, call_id: &str) -> bool {
        self.tool_calls.contains_key(call_id)
    }
}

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
