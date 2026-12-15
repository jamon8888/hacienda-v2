//! Workspace document store: status records and the clean corpus
//! (PRD chapters 5.5 and 6.1). Layout under the workspace root:
//!
//! ```text
//! .haven/clean/<doc_id>.md      pseudonymized markdown (v-latest)
//! .haven/status/<doc_id>.json   per-document pipeline status
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use haven_common::error::{HavenError, Result};

/// Text-bearing formats ingested by the M1 skeleton. Binary formats
/// (pdf/docx/...) arrive when the xberg adapter replaces the text engine.
pub const SUPPORTED_EXTS: &[&str] = &["md", "txt", "csv", "json", "toml", "yaml", "log", "eml"];

pub const SKIP_DIRS: &[&str] = &[".haven", ".git", "node_modules", "target", "__pycache__"];

/// What an extraction engine hands back for one file (PRD chapter 5.1:
/// xberg owns the format zoo; the real adapter ships behind the `xberg`
/// feature).
#[derive(Debug)]
pub struct RawDoc {
    /// Raw extracted text, before any pseudonymization.
    pub text: String,
    /// Short engine tag for provenance (audit payloads, status records).
    pub engine: String,
    /// Extraction confidence / coverage in `[0.0, 1.0]`. Engines with a
    /// quality signal (OCR, page coverage) set this; the in-tree text engine
    /// reports full confidence. Below the mirror floor the document is
    /// quarantined instead of published (HCV2-11).
    pub confidence: f32,
}

impl RawDoc {
    /// Fully trusted extraction result (confidence 1.0).
    pub fn new(text: String, engine: impl Into<String>) -> Self {
        RawDoc {
            text,
            engine: engine.into(),
            confidence: 1.0,
        }
    }
}

/// Extraction engine seam: `read_raw` used to be a hard `DocumentStore`
/// method; new formats arrive as a second implementation instead of
/// touching the ingest call sites.
pub trait Extractor: Send + Sync {
    fn name(&self) -> &'static str;
    /// Extensions this engine accepts; the scan walks exactly these files
    /// (the seam is engine-aware: the text engine sees UTF-8 formats, the
    /// real xberg engine sees the binary formats it compiled in).
    fn extensions(&self) -> &'static [&'static str];
    /// Extract raw text from one file. Unsupported formats must error,
    /// never guess.
    fn read_raw(&self, path: &Path) -> Result<RawDoc>;
}

/// The in-tree M1 engine: UTF-8 text formats only.
pub struct TextExtractor;

impl Extractor for TextExtractor {
    fn name(&self) -> &'static str {
        "text"
    }
    fn extensions(&self) -> &'static [&'static str] {
        SUPPORTED_EXTS
    }

    fn read_raw(&self, path: &Path) -> Result<RawDoc> {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !self.extensions().contains(&ext.as_str()) {
            return Err(HavenError::NotFound(format!(
                "unsupported format: {}",
                path.display()
            )));
        }
        Ok(RawDoc::new(fs::read_to_string(path)?, "text"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentRecord {
    pub doc_id: String,
    pub path: String,
    pub status: String,
    pub detections: usize,
    pub placeholders: usize,
    pub version: u32,
}

pub struct DocumentStore {
    root: PathBuf,
    extractor: Arc<dyn Extractor>,
}

fn doc_id_for(path: &Path) -> String {
    hex::encode(Sha256::digest(path.to_string_lossy().as_bytes()))[..16].to_string()
}

impl DocumentStore {
    /// Default store with the in-tree text engine.
    pub fn new(root: &Path) -> Self {
        Self::with_extractor(root, Arc::new(TextExtractor))
    }

    /// Store with an explicit extraction engine (tests, future xberg).
    pub fn with_extractor(root: &Path, extractor: Arc<dyn Extractor>) -> Self {
        let store = DocumentStore {
            root: root.to_path_buf(),
            extractor,
        };
        let _ = fs::create_dir_all(store.clean_dir());
        let _ = fs::create_dir_all(store.status_dir());
        store
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The configured extraction engine (name tag for audit payloads).
    pub fn extractor_name(&self) -> &'static str {
        self.extractor.name()
    }

    pub fn haven_dir(&self) -> PathBuf {
        self.root.join(".haven")
    }

    pub fn clean_dir(&self) -> PathBuf {
        self.haven_dir().join("clean")
    }

    pub fn status_dir(&self) -> PathBuf {
        self.haven_dir().join("status")
    }

    pub fn doc_id_for(&self, path: &Path) -> String {
        doc_id_for(path)
    }

    /// Content fingerprint of a source file. The incremental mirror stores
    /// only this digest (never the source path or its bytes) so unchanged
    /// files can be skipped without re-extraction or re-tokenization.
    pub fn fingerprint(&self, path: &Path) -> Result<String> {
        let bytes = fs::read(path)?;
        Ok(hex::encode(Sha256::digest(&bytes)))
    }

    /// Read raw text through the configured engine (the xberg seam).
    pub fn read_raw(&self, path: &Path) -> Result<RawDoc> {
        self.extractor.read_raw(path)
    }

    /// Whether the configured engine accepts this extension.
    pub fn supported(&self, path: &Path) -> bool {
        path.extension()
            .map(|e| {
                let e = e.to_string_lossy().to_ascii_lowercase();
                self.extractor.extensions().contains(&e.as_str())
            })
            .unwrap_or(false)
    }

    /// Walk the workspace (skipping `.haven` and tooling dirs) for supported files.
    pub fn scan(&self) -> Result<Vec<PathBuf>> {
        self.scan_under(&self.root)
    }

    /// Walk an arbitrary directory tree for supported files.
    pub fn scan_under(&self, dir: &Path) -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(e) => e,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().to_string();
                if p.is_dir() {
                    if SKIP_DIRS.contains(&name.as_str()) {
                        continue;
                    }
                    stack.push(p);
                } else if self.supported(&p) {
                    out.push(p);
                }
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn save_clean(&self, doc_id: &str, clean_text: &str) -> Result<PathBuf> {
        let path = self.clean_dir().join(format!("{doc_id}.md"));
        fs::write(&path, clean_text)?;
        Ok(path)
    }

    pub fn clean_text(&self, doc_id: &str) -> Result<String> {
        let path = self.clean_dir().join(format!("{doc_id}.md"));
        if !path.exists() {
            return Err(HavenError::NotFound(format!("clean text for {doc_id}")));
        }
        Ok(fs::read_to_string(path)?)
    }

    pub fn write_status(
        &self,
        path: &Path,
        doc_id: &str,
        status: &str,
        detections: usize,
        placeholders: usize,
        version: u32,
    ) -> Result<DocumentRecord> {
        let rec = DocumentRecord {
            doc_id: doc_id.to_string(),
            path: path.to_string_lossy().to_string(),
            status: status.to_string(),
            detections,
            placeholders,
            version,
        };
        let file = self.status_dir().join(format!("{doc_id}.json"));
        fs::write(&file, serde_json::to_vec_pretty(&rec).map_err(HavenError::Json)?)?;
        Ok(rec)
    }

    pub fn status(&self, doc_id: &str) -> Result<DocumentRecord> {
        let file = self.status_dir().join(format!("{doc_id}.json"));
        let raw = fs::read_to_string(&file)
            .map_err(|_| HavenError::NotFound(format!("document {doc_id}")))?;
        serde_json::from_str(&raw).map_err(HavenError::Json)
    }

    pub fn list(&self) -> Result<Vec<DocumentRecord>> {
        let mut out = Vec::new();
        if !self.status_dir().exists() {
            return Ok(out);
        }
        for entry in fs::read_dir(self.status_dir())?.flatten() {
            let p = entry.path();
            if p.extension().map(|e| e == "json").unwrap_or(false) {
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(rec) = serde_json::from_str::<DocumentRecord>(&raw) {
                        out.push(rec);
                    }
                }
            }
        }
        out.sort_by(|a, b| a.doc_id.cmp(&b.doc_id));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake second engine: upper-cases everything (proves the seam swaps
    /// without touching ingest call sites).
    struct UpperExtractor;

    impl Extractor for UpperExtractor {
        fn name(&self) -> &'static str {
            "upper"
        }

        fn extensions(&self) -> &'static [&'static str] {
            SUPPORTED_EXTS
        }

        fn read_raw(&self, path: &Path) -> Result<RawDoc> {
            Ok(RawDoc::new(
                fs::read_to_string(path)?.to_uppercase(),
                "upper",
            ))
        }
    }

    #[test]
    fn scan_skips_haven_and_lists_supported() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        fs::write(root.join("notes.md"), "hello").expect("write");
        fs::create_dir_all(root.join(".haven/clean")).expect("dir");
        fs::write(root.join(".haven/clean/junk.md"), "internal").expect("write");
        fs::write(root.join("img.bin"), "nope").expect("write");
        let store = DocumentStore::new(root);
        let found = store.scan().expect("scan");
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().expect("name").to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["notes.md".to_string()]);
    }

    #[test]
    fn extractor_seam_swaps_read_raw() {
        let tmp = tempfile::tempdir().expect("tmp");
        fs::write(tmp.path().join("a.md"), "hello").expect("write");
        fs::write(tmp.path().join("img.bin"), "nope").expect("write");

        let store = DocumentStore::with_extractor(tmp.path(), Arc::new(UpperExtractor));
        assert_eq!(store.extractor_name(), "upper");
        let raw = store.read_raw(&tmp.path().join("a.md")).expect("raw");
        assert_eq!(raw.text, "HELLO");
        assert_eq!(raw.engine, "upper");

        // the default store keeps the text engine and its format gate
        let plain = DocumentStore::new(tmp.path());
        assert_eq!(plain.extractor_name(), "text");
        let raw = plain.read_raw(&tmp.path().join("a.md")).expect("raw");
        assert_eq!(raw.text, "hello");
        assert_eq!(raw.engine, "text");
        assert!(plain.read_raw(&tmp.path().join("img.bin")).is_err());
    }
}
