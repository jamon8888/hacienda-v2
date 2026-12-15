//! haven.toml configuration model (PRD appendix A).

use std::path::{Path, PathBuf};
use std::{ffi::OsString, fs};

use serde::{Deserialize, Serialize};

use crate::error::{HavenError, Result};

/// Who may call restore. Defaults follow PRD chapter 7: deny for agents,
/// full for the interactive UI after passphrase re-entry (the UI gate is
/// enforced outside this skeleton).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RestoreMode {
    Full,
    Redacted,
    #[default]
    Deny,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct HavenConfig {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub workspace: WorkspaceConfig,
    /// Optional clean working tree exposed to the coding agent. It must be
    /// physically separate from the trusted source and its `.haven` vault.
    #[serde(default)]
    pub mirror: MirrorConfig,
    /// Opaque matter identity. When set, its placeholder namespace is
    /// persisted and nonce-scoped; when absent the default matter keeps the
    /// legacy `<Name_0>` token format.
    #[serde(default)]
    pub matter: MatterConfig,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub upstream: UpstreamConfig,
    /// Extraction engine behind the `Extractor` seam.
    #[serde(default)]
    pub extraction: ExtractionConfig,
    /// Detection stack: rule packs, optionally fused with the neural layer.
    #[serde(default)]
    pub detection: DetectionConfig,
    /// Search reader. Accepts both `[search]` and the legacy `[xerj]` key.
    #[serde(default, alias = "xerj")]
    pub search: SearchConfig,
}

/// Which engine answers `/v1/search` and receives the delta reindex pushes.
///
/// PRD deviation (registered): the xerj sidecar is replaced as the default
/// reader by a **local Qwen GGUF embedding index** (llama-server
/// `/v1/embeddings` + in-process cosine index). The HTTP sidecar stays
/// available as `backend = "sidecar"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SearchBackend {
    /// Local Qwen GGUF embeddings + in-process cosine index (default).
    #[default]
    Local,
    /// Legacy xerj HTTP sidecar.
    Sidecar,
    /// No index: `/v1/search` answers 503 (fail closed).
    None,
}

/// Extraction engine behind the `Extractor` seam (PRD chapter 5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExtractionEngine {
    /// In-tree UTF-8 text engine (md/txt/csv/json/toml/yaml/log/eml).
    #[default]
    Text,
    /// xberg 1.5.x (112 formats, native-first PDF + per-page OCR). Refused
    /// at assembly until the real adapter lands (M2/M3).
    Xberg,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ExtractionConfig {
    #[serde(default)]
    pub engine: ExtractionEngine,
}

/// Detection stack engine (PRD chapter 5.2: rules + neural ensemble).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DetectionEngine {
    /// Deterministic rule packs only (near-zero false positives, default).
    #[default]
    Rules,
    /// Rules fused with the GLiNER neural layer (rules + neural ensemble).
    /// Requires `[detection] model_path` and the `gliner` cargo feature
    /// (in-process ONNX Runtime, ADR-4); otherwise refused at assembly.
    Gliner,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DetectionConfig {
    #[serde(default)]
    pub engine: DetectionEngine,
    /// Neural confidence floor (only used by the GLiNER engine).
    #[serde(default = "default_detection_threshold")]
    pub threshold: f32,
    /// Model directory (model.onnx + tokenizer.json + gliner_config.json)
    /// for the GLiNER engine, as shipped by the onnx-community exports.
    #[serde(default)]
    pub model_path: Option<String>,
}

impl Default for DetectionConfig {
    fn default() -> Self {
        DetectionConfig {
            engine: DetectionEngine::Rules,
            threshold: default_detection_threshold(),
            model_path: None,
        }
    }
}

fn default_detection_threshold() -> f32 {
    0.5
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_rest_port")]
    pub rest_port: u16,
    #[serde(default = "default_proxy_port")]
    pub proxy_port: u16,
    /// Static bearer token for the REST surface. When absent, one is
    /// generated at startup and printed once to stderr.
    #[serde(default)]
    pub token: Option<String>,
    /// PRD chapter 8: the loopback bind IS the trust boundary. Setting
    /// `expose_network = true` deliberately overrides it (multi-host labs).
    #[serde(default)]
    pub expose_network: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkspaceConfig {
    #[serde(default = "default_root")]
    pub root: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MirrorConfig {
    /// Separate output directory for agent-visible, pseudonymized files.
    #[serde(default)]
    pub root: Option<PathBuf>,
    /// Confidence floor for publishing a document to the mirror. An
    /// extraction below this confidence, or any resolved detection below it,
    /// quarantines the document until a steward clears it (HCV2-11). The
    /// in-tree rule packs score at 0.90+ except the heuristic phone pack
    /// (0.60), so the default keeps ordinary matters flowing.
    #[serde(default = "default_mirror_confidence")]
    pub min_confidence: f32,
    /// Distinct credential required to clear a quarantined document. It is
    /// checked in addition to the REST bearer token and a UI surface header.
    /// When unset, no steward can clear a document (fail closed).
    #[serde(default)]
    pub steward_token: Option<String>,
}

impl Default for MirrorConfig {
    fn default() -> Self {
        MirrorConfig {
            root: None,
            min_confidence: default_mirror_confidence(),
            steward_token: None,
        }
    }
}

fn default_mirror_confidence() -> f32 {
    0.5
}

/// Matter identity for placeholder scoping (R24). The id is opaque and never
/// appears in logs; it only keys the persisted namespace and tags tokens.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MatterConfig {
    #[serde(default)]
    pub id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PolicyConfig {
    #[serde(default)]
    pub agent_restore: RestoreMode,
    #[serde(default = "default_ui_restore")]
    pub ui_restore: RestoreMode,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct UpstreamConfig {
    /// e.g. https://api.anthropic.com - when unset the proxy answers 503.
    #[serde(default)]
    pub anthropic_base_url: Option<String>,
    /// e.g. https://api.openai.com/v1
    #[serde(default)]
    pub openai_base_url: Option<String>,
    /// Upstream call timeout in seconds.
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

/// Search reader configuration. Old `[xerj]` sections keep working: if
/// `backend` is omitted but `base_url` is set, the sidecar mode is assumed.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchConfig {
    #[serde(default)]
    pub backend: Option<SearchBackend>,
    /// Sidecar mode (real xerj engine, ES-compatible API): e.g.
    /// http://127.0.0.1:9200 - the node binds loopback only.
    #[serde(default)]
    pub base_url: Option<String>,
    /// xerj index holding the clean corpus passages.
    #[serde(default = "default_index_name")]
    pub index_name: String,
    /// Max characters per indexed passage (article-aware chunking).
    #[serde(default = "default_passage_chars")]
    pub passage_chars: usize,
    /// Local mode: OpenAI-compatible embeddings endpoint served by
    /// llama-server running the Qwen GGUF model (launch/qwen-serve.sh).
    /// In sidecar mode the same endpoint embeds passages and queries for
    /// the kNN leg of the hybrid search.
    #[serde(default = "default_embeddings_url")]
    pub embeddings_url: String,
    /// Model name forwarded to /v1/embeddings (llama-server ignores it).
    #[serde(default)]
    pub model: Option<String>,
    /// Prefix prepended to queries; Qwen3-Embedding quality benefits from
    /// an "Instruct: ...\nQuery: " style prefix tailored to the corpus.
    #[serde(default)]
    pub query_prefix: String,
    /// Stored snippet length per document (clean text prefix).
    #[serde(default = "default_snippet_chars")]
    pub snippet_chars: usize,
    /// Optional local chat endpoint for `/v1/ask` (OpenAI-compatible
    /// `/v1/chat/completions`, e.g. llama-server on a Qwen3-Instruct
    /// GGUF - see `launch/qwen-chat.sh`). Unset: `/v1/ask` answers
    /// UNKNOWN (fail closed, ADR-10).
    #[serde(default)]
    pub answers_url: Option<String>,
    /// Model name forwarded with ask requests (llama-server ignores it).
    #[serde(default)]
    pub answers_model: Option<String>,
    #[serde(default = "default_xerj_timeout")]
    pub timeout_secs: u64,
}

impl Default for SearchConfig {
    fn default() -> Self {
        SearchConfig {
            backend: None,
            base_url: None,
            index_name: default_index_name(),
            passage_chars: default_passage_chars(),
            embeddings_url: default_embeddings_url(),
            model: None,
            query_prefix: String::new(),
            snippet_chars: default_snippet_chars(),
            answers_url: None,
            answers_model: None,
            timeout_secs: default_xerj_timeout(),
        }
    }
}

impl SearchConfig {
    /// Backend resolution: explicit `backend` wins; otherwise a legacy
    /// `base_url` means sidecar, anything else means the local reader.
    pub fn resolved_backend(&self) -> SearchBackend {
        match self.backend {
            Some(b) => b,
            None => {
                if self.base_url.is_some() {
                    SearchBackend::Sidecar
                } else {
                    SearchBackend::Local
                }
            }
        }
    }
}

fn default_index_name() -> String {
    "haven_clean".to_string()
}
fn default_passage_chars() -> usize {
    1200
}
fn default_embeddings_url() -> String {
    "http://127.0.0.1:8734".to_string()
}
fn default_snippet_chars() -> usize {
    200
}
fn default_xerj_timeout() -> u64 {
    10
}

fn default_bind() -> String {
    "127.0.0.1".to_string()
}
fn default_rest_port() -> u16 {
    8090
}
fn default_proxy_port() -> u16 {
    8787
}
fn default_root() -> PathBuf {
    PathBuf::from(".")
}
fn default_ui_restore() -> RestoreMode {
    RestoreMode::Full
}
fn default_timeout() -> u64 {
    60
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            bind: default_bind(),
            rest_port: default_rest_port(),
            proxy_port: default_proxy_port(),
            token: None,
            expose_network: false,
        }
    }
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        WorkspaceConfig {
            root: default_root(),
        }
    }
}

impl Default for PolicyConfig {
    fn default() -> Self {
        PolicyConfig {
            agent_restore: RestoreMode::Deny,
            ui_restore: default_ui_restore(),
        }
    }
}

impl HavenConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| HavenError::Config(format!("cannot read {}: {e}", path.display())))?;
        toml::from_str(&raw).map_err(|e| HavenError::Toml(e.to_string()))
    }

    /// Startup invariants (PRD chapter 8, trust boundaries). Called by the
    /// gateway before anything binds a socket.
    pub fn validate(&self) -> Result<()> {
        if !self.server.expose_network {
            let loopback = self
                .server
                .bind
                .parse::<std::net::IpAddr>()
                .map(|ip| ip.is_loopback())
                .unwrap_or(false);
            if !loopback {
                return Err(HavenError::Config(format!(
                    "server.bind '{}' is not a loopback address; PII-relevant surfaces must stay loopback-only unless [server] expose_network = true",
                    self.server.bind
                )));
            }
        }
        if let Some(mirror) = &self.mirror.root {
            validate_mirror_root(&self.workspace.root, mirror)?;
        }
        Ok(())
    }
}

fn normalized_future_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut existing = absolute.as_path();
    let mut suffix: Vec<OsString> = Vec::new();
    while !existing.exists() {
        let name = existing.file_name().ok_or_else(|| {
            HavenError::Config(format!("cannot resolve configured path {}", path.display()))
        })?;
        suffix.push(name.to_os_string());
        existing = existing.parent().ok_or_else(|| {
            HavenError::Config(format!("cannot resolve configured path {}", path.display()))
        })?;
    }
    let mut resolved = fs::canonicalize(existing)?;
    for component in suffix.iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn reject_symlink_tree(root: &Path) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                return Err(HavenError::Config(format!(
                    "mirror contains a symbolic link and may expose trusted files: {}",
                    path.display()
                )));
            }
            if metadata.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(())
}

/// Refuse mirror paths that overlap originals/vault material or resolve
/// through an existing symlink. The source root contains the current vault
/// at `.haven`, so disjointness protects originals, manifests, keys and logs.
pub fn validate_mirror_root(source_root: &Path, mirror_root: &Path) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(mirror_root) {
        if metadata.file_type().is_symlink() {
            return Err(HavenError::Config(
                "mirror root must not be a symbolic link".into(),
            ));
        }
    }
    let source = normalized_future_path(source_root)?;
    let mirror = normalized_future_path(mirror_root)?;
    if overlaps(&source, &mirror) {
        return Err(HavenError::Config(
            "mirror root must be separate from the trusted source tree and its .haven vault".into(),
        ));
    }
    if mirror.exists() {
        reject_symlink_tree(&mirror)?;
    }
    Ok(())
}
