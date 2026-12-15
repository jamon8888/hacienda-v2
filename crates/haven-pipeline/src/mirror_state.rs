//! Persistent per-document mirror state (HCV2-11, issue #12).
//!
//! This file lives in the **trusted** `.haven` area next to the manifests and
//! namespace. It carries only opaque, value-free facts about each source
//! document: its id (a hash of the source path), a content hash, the outcome
//! of each pipeline stage, the review decision, and the *pseudonymized*
//! output path relative to the mirror root. Source paths, extracted text and
//! original entity values are never written here and never reach the mirror.
//!
//! Because the state survives a gateway restart, a quarantined document stays
//! absent from the agent-visible tree until an authenticated steward clears
//! that specific document id.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use haven_common::error::{HavenError, Result};

/// Bump when the on-disk shape changes; older state is refused, not guessed.
pub const MIRROR_STATE_VERSION: u32 = 1;
const STATE_FILE: &str = "mirror_state.json";

/// Outcome of one pipeline stage for one document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    /// Stage does not apply (e.g. tokenization of a withheld image).
    NotApplicable,
    Ok,
    /// The stage failed (e.g. extraction could not read the file).
    Failed,
    /// The stage succeeded but its confidence is below the mirror floor.
    LowConfidence,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageState {
    pub status: StageStatus,
    /// Short engine/recognizer tag - never a source path or a value.
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    #[serde(default)]
    pub placeholders: usize,
}

impl StageState {
    pub fn new(status: StageStatus, engine: impl Into<String>) -> Self {
        StageState {
            status,
            engine: engine.into(),
            confidence: None,
            placeholders: 0,
        }
    }

    pub fn not_applicable() -> Self {
        Self::new(StageStatus::NotApplicable, "none")
    }
}

/// Who owns the document's visibility decision. A clearing is bound to the
/// steward identity and a timestamp, so the review action is attributable
/// without recording any document content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ReviewState {
    /// The document passed every confidence gate; no steward action needed.
    NotRequired,
    /// Quarantined: absent from the mirror until explicitly cleared.
    Pending {
        /// Coarse classification only: `extraction_failed`,
        /// `extraction_low_confidence` or `detection_low_confidence`.
        reason: String,
    },
    Cleared {
        by: String,
        at_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MirrorDocumentState {
    /// Hash of the source path (the same opaque id the manifest store uses).
    pub doc_id: String,
    /// SHA-256 of the source bytes; the content-hash cache key.
    pub content_hash: String,
    pub extraction: StageState,
    pub detection: StageState,
    pub tokenization: StageState,
    pub review: ReviewState,
    /// Pseudonymized output path, relative to the mirror root.
    pub mirror_path: String,
}

impl MirrorDocumentState {
    /// True while the document must be absent from the agent-visible mirror.
    pub fn quarantined(&self) -> bool {
        matches!(self.review, ReviewState::Pending { .. })
    }

    /// True when the document is eligible for publication (barring a missing
    /// output file, which the builder regenerates from the trusted clean copy).
    pub fn publishable(&self) -> bool {
        !self.quarantined() && self.extraction.status == StageStatus::Ok
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MirrorState {
    pub version: u32,
    pub documents: BTreeMap<String, MirrorDocumentState>,
}

impl Default for MirrorState {
    fn default() -> Self {
        MirrorState {
            version: MIRROR_STATE_VERSION,
            documents: BTreeMap::new(),
        }
    }
}

/// Trusted-side store for the incremental mirror state.
pub struct MirrorStateStore {
    path: PathBuf,
}

impl MirrorStateStore {
    /// State is keyed off the workspace root, so it lands under the trusted
    /// `.haven` directory and can never be confused with mirror output.
    pub fn new(workspace_root: &Path) -> Self {
        MirrorStateStore {
            path: workspace_root.join(".haven").join(STATE_FILE),
        }
    }

    pub fn load(&self) -> Result<MirrorState> {
        if !self.path.exists() {
            return Ok(MirrorState::default());
        }
        let raw = fs::read(&self.path)?;
        let state: MirrorState = serde_json::from_slice(&raw).map_err(HavenError::Json)?;
        if state.version != MIRROR_STATE_VERSION {
            return Err(HavenError::Config(format!(
                "unsupported mirror state version {}; refusing to guess",
                state.version
            )));
        }
        // A tampered state file must not be able to steer a write outside the
        // mirror root. Refuse absolute paths and parent traversal on load.
        if state
            .documents
            .values()
            .any(|doc| !safe_relative(&doc.mirror_path))
        {
            return Err(HavenError::Config(
                "mirror state contains an unsafe output path".into(),
            ));
        }
        Ok(state)
    }

    pub fn save(&self, state: &MirrorState) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(state).map_err(HavenError::Json)?;
        write_atomic(&self.path, &bytes)
    }
}

/// Only relative paths built from `Component::Normal` parts are accepted as
/// mirror outputs. This blocks `..`, absolute paths and prefix escapes even
/// if a trusted state file is edited by hand.
pub fn safe_relative(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return false;
    }
    path.components()
        .all(|component| matches!(component, Component::Normal(_)))
}

/// Write `content` to `path` through a uniquely named sibling temp file and
/// rename it into place. Readers see either the old file or the complete new
/// one, never a half-written mirror output or state file.
pub(crate) fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| HavenError::Config("output file has no parent directory".into()))?;
    fs::create_dir_all(parent)?;
    let mut temporary = path.to_path_buf();
    let pid = std::process::id();
    for attempt in 0..100u32 {
        temporary.set_extension(format!("tmp-{pid}-{attempt}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(mut file) => {
                file.write_all(content)?;
                file.sync_all()?;
                drop(file);
                fs::rename(&temporary, path)?;
                let _ = fs::File::open(parent).and_then(|dir| dir.sync_all());
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(HavenError::Config(
        "could not reserve a temporary output file".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips_without_source_paths() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let store = MirrorStateStore::new(tmp.path());
        let mut state = MirrorState::default();
        state.documents.insert(
            "abcd1234abcd1234".to_string(),
            MirrorDocumentState {
                doc_id: "abcd1234abcd1234".to_string(),
                content_hash: "ff".repeat(32),
                extraction: StageState::new(StageStatus::Ok, "text"),
                detection: StageState::new(StageStatus::LowConfidence, "rule-packs"),
                tokenization: StageState::not_applicable(),
                review: ReviewState::Pending {
                    reason: "detection_low_confidence".to_string(),
                },
                mirror_path: "dir-abc/file-def.md".to_string(),
            },
        );
        store.save(&state).expect("save");
        let reloaded = store.load().expect("load");
        assert_eq!(reloaded, state);
        assert!(reloaded.documents["abcd1234abcd1234"].quarantined());
        let raw = fs::read_to_string(store.path).expect("raw state");
        assert!(!raw.contains("trusted-source"));
        assert!(!raw.contains("ada@example.invalid"));
    }

    #[test]
    fn unsafe_relative_paths_are_refused() {
        assert!(safe_relative("dir-a/file-b.md"));
        assert!(!safe_relative("../escape.md"));
        assert!(!safe_relative("/absolute.md"));
        assert!(!safe_relative("dir/../file.md"));
    }
}
