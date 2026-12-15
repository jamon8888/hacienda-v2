//! One error type across the workspace; `anyhow` is only allowed at the
//! binary edge (PRD chapter 13: thiserror per crate, shared vocabulary here).

use thiserror::Error;

pub type Result<T> = std::result::Result<T, HavenError>;

#[derive(Debug, Error)]
pub enum HavenError {
    #[error("config error: {0}")]
    Config(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("toml error: {0}")]
    Toml(String),

    #[error("crypto error")]
    Crypto,

    /// A persisted or presented placeholder namespace failed validation.
    #[error("namespace error: {0}")]
    Namespace(String),

    /// gaze contract: restores replace *issued* placeholders only and refuse
    /// unknown ones outright (PRD chapter 5.3).
    #[error("restore refused, unknown placeholders: {unknown:?}")]
    RestoreRefused { unknown: Vec<String> },

    #[error("audit chain broken at record {seq}")]
    AuditChainBroken { seq: u64 },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("upstream unavailable: {0}")]
    Upstream(String),

    #[error("policy denied: {0}")]
    PolicyDenied(String),

    /// Caller authentication is missing or empty. The message is a fixed
    /// rule label only and never echoes a presented credential.
    #[error("unauthorized: {0}")]
    Unauthorized(String),
}
