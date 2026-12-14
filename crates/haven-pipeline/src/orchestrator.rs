//! Orchestration: ties the document store, detectors, tokenizer, manifest
//! vault, audit log and reindexer into the M1 flows of PRD chapter 6
//! (ingest, annotate + delta reindex, policy-gated restore).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use tracing::{info, warn};

use haven_common::config::validate_mirror_root;
use haven_common::error::{HavenError, Result};
use haven_common::model::{Detection, EntityKind, Recognizer};
use haven_common::session::SessionNS;
use haven_vault::audit::AuditLog;
use haven_vault::manifest::{Manifest, ManifestStore};
use haven_vault::namespace::NamespaceStore;

use crate::detector::{resolve_with_manual_priority, Detector};
use crate::reindexer::Reindexer;
use crate::store::DocumentStore;
use crate::tokenizer::tokenize;

/// Number of manual occurrences one annotation may mark (cap against
/// pathological snippets).
const MAX_MANUAL_HITS: usize = 64;
const WITHHELD_IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "tif", "tiff", "bmp", "heic",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MirrorBuildReport {
    pub mirrored_documents: usize,
    pub withheld_images: usize,
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Poison-tolerant mutex lock: a panic in one request must not wedge the
/// whole gateway.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct Pipeline {
    pub store: DocumentStore,
    pub manifests: Arc<ManifestStore>,
    pub detector: Arc<dyn Detector>,
    pub reindexer: Arc<dyn Reindexer>,
    /// Fact ledger behind `/v1/facts` + `/v1/ask` (ADR-10): passage facts
    /// cut from the clean text only, refreshed on ingest + annotate.
    pub facts: Arc<crate::facts::FactStore>,
    pub audit: Arc<Mutex<AuditLog>>,
    pub ns: Arc<Mutex<SessionNS>>,
    /// Persists the namespace so minted indices survive a gateway restart.
    pub ns_store: Arc<NamespaceStore>,
    pub session: String,
}

impl Pipeline {
    /// Build the first agent-visible mirror as Markdown files in a separate
    /// tree. Raw paths and content stay in the trusted workspace; the mirror
    /// receives only extracted, tokenized text and image-withheld stubs.
    pub fn build_mirror(&self, mirror_root: &Path) -> Result<MirrorBuildReport> {
        let mirror_root = if mirror_root.is_absolute() {
            mirror_root.to_path_buf()
        } else {
            std::env::current_dir()?.join(mirror_root)
        };
        validate_mirror_root(self.store.root(), &mirror_root)?;
        let parent = mirror_root
            .parent()
            .ok_or_else(|| HavenError::Config("mirror root must have a parent directory".into()))?;
        fs::create_dir_all(parent)?;
        let had_empty_root = if mirror_root.exists() {
            if !mirror_root.is_dir() || fs::read_dir(&mirror_root)?.next().is_some() {
                return Err(HavenError::Config(
                    "mirror root must be empty before its first build".into(),
                ));
            }
            true
        } else {
            false
        };
        let staging_root = parent.join(format!(
            ".hacienda-mirror-stage-{}-{}",
            std::process::id(),
            now_millis()
        ));
        validate_mirror_root(self.store.root(), &staging_root)?;
        fs::create_dir(&staging_root)?;
        let staged = self.build_mirror_into(&staging_root);
        let report = match staged {
            Ok(report) => report,
            Err(error) => {
                let _ = fs::remove_dir_all(&staging_root);
                return Err(error);
            }
        };
        if had_empty_root {
            if let Err(error) = fs::remove_dir(&mirror_root) {
                let _ = fs::remove_dir_all(&staging_root);
                return Err(error.into());
            }
        }
        if let Err(error) = fs::rename(&staging_root, &mirror_root) {
            let _ = fs::remove_dir_all(&staging_root);
            return Err(error.into());
        }
        lock(&self.audit).append(
            "system",
            "mirror_build",
            None,
            &json!({
                "mirrored_documents": report.mirrored_documents,
                "withheld_images": report.withheld_images,
            }),
        )?;
        Ok(report)
    }

    fn build_mirror_into(&self, mirror_root: &Path) -> Result<MirrorBuildReport> {
        let mut pending = vec![self.store.root().to_path_buf()];
        let mut sources = Vec::new();
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let source = entry.path();
                let metadata = fs::symlink_metadata(&source)?;
                if metadata.file_type().is_symlink() {
                    continue;
                }
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if metadata.is_dir() {
                    if !crate::store::SKIP_DIRS.contains(&name.as_ref()) {
                        pending.push(source);
                    }
                } else if self.store.supported(&source) || is_withheld_image(&source) {
                    sources.push(source);
                }
            }
        }
        sources.sort();

        let mut report = MirrorBuildReport {
            mirrored_documents: 0,
            withheld_images: 0,
        };
        for source in sources {
            let relative = source.strip_prefix(self.store.root()).map_err(|_| {
                HavenError::Config("source path escaped the trusted workspace".into())
            })?;
            let destination = self.pseudonymized_mirror_path(relative, mirror_root)?;
            let (content, withheld) = if is_withheld_image(&source) {
                ("[Image content withheld by Hacienda.]\n".to_string(), true)
            } else {
                let record = self.ingest_file(&source).map_err(|_| {
                    HavenError::Upstream(
                        "mirror build failed; source details are restricted".into(),
                    )
                })?;
                (self.store.clean_text(&record.doc_id)?, false)
            };
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            write_atomic(&destination, content.as_bytes())?;
            if withheld {
                report.withheld_images += 1;
            } else {
                report.mirrored_documents += 1;
            }
        }
        Ok(report)
    }

    fn pseudonymized_mirror_path(&self, relative: &Path, mirror_root: &Path) -> Result<PathBuf> {
        let mut output = mirror_root.to_path_buf();
        let components: Vec<_> = relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(value) => Some(value.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        if components.is_empty() {
            return Err(HavenError::Config("empty source-relative path".into()));
        }
        let last = components.len() - 1;
        let mut namespace = lock(&self.ns);
        for (index, component) in components.iter().enumerate() {
            let (token, _) = namespace.mint(EntityKind::Custom, component);
            // Scoped tokens contain only data that is safe to encode in a
            // cross-platform filename once their punctuation is removed.
            let safe_token: String = token
                .trim_matches('<')
                .trim_matches('>')
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            let leaf = if index == last {
                format!("file-{safe_token}.md")
            } else {
                format!("dir-{safe_token}")
            };
            output.push(leaf);
        }
        self.ns_store.save(&namespace)?;
        Ok(output)
    }

    /// Ingest every supported file under the workspace root (or an
    /// explicit directory).
    pub fn ingest_dir(&self, dir: Option<&Path>) -> Result<Vec<crate::store::DocumentRecord>> {
        let paths = match dir {
            Some(d) => self.store.scan_under(d)?,
            None => self.store.scan()?,
        };
        let mut records = Vec::new();
        for p in paths {
            match self.ingest_file(&p) {
                Ok(rec) => records.push(rec),
                Err(e) => warn!(path = %p.display(), error = %e, "ingest failed"),
            }
        }
        Ok(records)
    }

    /// Full ingest of one file: raw -> detections -> clean + manifest v(n+1)
    /// -> status -> audit -> delta reindex. Only this stage touches raw
    /// bytes (PRD figure 1).
    pub fn ingest_file(&self, path: &Path) -> Result<crate::store::DocumentRecord> {
        let raw_doc = self.store.read_raw(path)?;
        let raw = raw_doc.text;
        let detections = resolve_with_manual_priority(self.detector.detect(&raw));
        let doc_id = self.store.doc_id_for(path);
        let (clean, entries, n_dets) = {
            let mut ns = lock(&self.ns);
            let doc = tokenize(&raw, &detections, &self.session, &mut ns, now_millis());
            self.ns_store.save(&ns)?;
            (doc.clean_text, doc.entries, detections.len())
        };
        let version = self
            .manifests
            .latest_version(&self.session, &doc_id)?
            .map_or(1, |v| v + 1);
        self.manifests.save(&Manifest {
            session: self.session.clone(),
            doc_id: doc_id.clone(),
            version,
            entries: entries.clone(),
        })?;
        self.store.save_clean(&doc_id, &clean)?;
        let rec =
            self.store
                .write_status(path, &doc_id, "indexed", n_dets, entries.len(), version)?;
        lock(&self.audit).append(
            "system",
            "ingest",
            Some(&doc_id),
            &json!({
                "path": path.display().to_string(),
                "detections": n_dets,
                "placeholders": entries.len(),
                "version": version,
                "engine": raw_doc.engine,
            }),
        )?;
        // Fact ledger (ADR-10): one text fact per article-aware passage
        // of the clean text, refreshed on every re-ingest.
        self.facts.replace_source(&doc_id, &clean);
        self.reindexer.reindex(&[(doc_id.clone(), clean)]);
        info!(doc_id = %doc_id, version, placeholders = entries.len(), "ingested");
        Ok(rec)
    }

    /// Manual annotation (PRD 6.3): re-detect, let the human span shadow
    /// overlapping automatic detections, re-tokenize under the same session
    /// namespace, bump the manifest version, delta reindex, audit.
    pub fn annotate(
        &self,
        doc_id: &str,
        snippet: &str,
        kind: EntityKind,
    ) -> Result<crate::store::DocumentRecord> {
        if snippet.trim().is_empty() {
            return Err(HavenError::Config("empty annotation snippet".into()));
        }
        let status = self.store.status(doc_id)?;
        let path = PathBuf::from(&status.path);
        let raw = self.store.read_raw(&path)?.text;

        let mut detections = resolve_with_manual_priority(self.detector.detect(&raw));
        let mut marked = 0usize;
        let mut from = 0usize;
        while let Some(pos) = raw[from..].find(snippet) {
            let start = from + pos;
            let end = start + snippet.len();
            detections.push(Detection {
                kind,
                start,
                end,
                score: 1.0,
                recognizer: Recognizer::Manual,
            });
            marked += 1;
            from = end;
            if marked >= MAX_MANUAL_HITS {
                break;
            }
        }
        if marked == 0 {
            return Err(HavenError::NotFound(format!(
                "snippet not present in {doc_id}"
            )));
        }
        let resolved = resolve_with_manual_priority(detections);
        let (clean, entries) = {
            let mut ns = lock(&self.ns);
            let doc = tokenize(&raw, &resolved, &self.session, &mut ns, now_millis());
            self.ns_store.save(&ns)?;
            (doc.clean_text, doc.entries)
        };
        let version = self
            .manifests
            .latest_version(&self.session, doc_id)?
            .map_or(1, |v| v + 1);
        self.manifests.save(&Manifest {
            session: self.session.clone(),
            doc_id: doc_id.to_string(),
            version,
            entries: entries.clone(),
        })?;
        self.store.save_clean(doc_id, &clean)?;
        let rec = self.store.write_status(
            &path,
            doc_id,
            "annotated",
            resolved.len(),
            entries.len(),
            version,
        )?;
        lock(&self.audit).append(
            "user",
            "annotate",
            Some(doc_id),
            &json!({
                "kind": kind.label(),
                "snippet_len": snippet.len(),
                "occurrences": marked,
                "version": version,
            }),
        )?;
        // The clean text changed, so the fact ledger refreshes too
        // (ADR-10) before the delta reindex consumes `clean`.
        self.facts.replace_source(doc_id, &clean);
        self.reindexer.reindex(&[(doc_id.to_string(), clean)]);
        info!(doc_id = %doc_id, version, "annotation applied");
        Ok(rec)
    }

    /// Policy-gated restore (PRD chapter 7). The caller (gateway route)
    /// enforces the surface policy; this method performs the restore and
    /// records it.
    pub fn restore(
        &self,
        actor: &str,
        doc_id: &str,
        version: Option<u32>,
        requested: &[String],
    ) -> Result<BTreeMap<String, String>> {
        let v = match version {
            Some(v) => v,
            None => self
                .manifests
                .latest_version(&self.session, doc_id)?
                .ok_or_else(|| HavenError::NotFound(doc_id.to_string()))?,
        };
        let map = match self.manifests.restore(&self.session, doc_id, v, requested) {
            Ok(map) => map,
            Err(HavenError::RestoreRefused { unknown }) => {
                // Fail closed AND leave evidence. Only the count is recorded;
                // a refused token (value or fragment) is never written to the
                // audit or to any log.
                lock(&self.audit).append(
                    actor,
                    "restore_refused",
                    Some(doc_id),
                    &json!({"version": v, "count": unknown.len()}),
                )?;
                return Err(HavenError::RestoreRefused { unknown });
            }
            Err(e) => return Err(e),
        };
        lock(&self.audit).append(
            actor,
            "restore",
            Some(doc_id),
            &json!({"version": v, "count": map.len()}),
        )?;
        Ok(map)
    }
}

fn is_withheld_image(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| WITHHELD_IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn write_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| HavenError::Config("mirror file has no parent".into()))?;
    let mut temporary = path.to_path_buf();
    let pid = std::process::id();
    let mut file = None;
    for attempt in 0..100u32 {
        temporary.set_extension(format!("tmp-{pid}-{attempt}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(opened) => {
                file = Some(opened);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let mut file =
        file.ok_or_else(|| HavenError::Config("could not reserve mirror temp file".into()))?;
    file.write_all(content)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, path)?;
    let _ = fs::File::open(parent).and_then(|directory| directory.sync_all());
    Ok(())
}
