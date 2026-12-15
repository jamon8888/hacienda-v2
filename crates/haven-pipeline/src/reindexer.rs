//! Delta reindexing seam (PRD chapters 5.4 and 6.3).
//!
//! After an ingest or a manual annotation, only the affected documents are
//! re-embedded into xerj - with the **clean** (pseudonymized) text, so the
//! search corpus never contains raw PII. Implementations:
//! - [`LoggingReindexer`]: no-op that records what xerj would be told.
//! - [`crate::xerj::XerjClient`]: pushes documents to the xerj sidecar.

use std::collections::HashSet;

use tracing::info;

pub trait Reindexer: Send + Sync {
    /// Push the new clean text for each affected document.
    fn reindex(&self, docs: &[(String, String)]);
}

/// No-op that records what xerj would be told.
pub struct LoggingReindexer;

impl Reindexer for LoggingReindexer {
    fn reindex(&self, docs: &[(String, String)]) {
        let unique: HashSet<&String> = docs.iter().map(|(id, _)| id).collect();
        info!(
            docs = unique.len(),
            "delta reindex requested (no xerj sidecar configured)"
        );
    }
}
