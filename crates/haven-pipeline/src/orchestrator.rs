//! Orchestration: ties the document store, detectors, tokenizer, manifest
//! vault, audit log and reindexer into the M1 flows of PRD chapter 6
//! (ingest, annotate + delta reindex, policy-gated restore).

use std::collections::{BTreeMap, HashSet};
use std::fs;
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
use crate::mirror_state::{
    safe_relative, write_atomic, MirrorDocumentState, MirrorStateStore, ReviewState, StageState,
    StageStatus,
};
use crate::reindexer::Reindexer;
use crate::sanitize;
use crate::store::DocumentStore;
use crate::tokenizer::tokenize;

/// Number of manual occurrences one annotation may mark (cap against
/// pathological snippets).
const MAX_MANUAL_HITS: usize = 64;
const WITHHELD_IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "tif", "tiff", "bmp", "heic",
];
const WITHHELD_IMAGE_TEXT: &str = "[Image content withheld by Hacienda.]\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MirrorBuildReport {
    /// Documents with a present, agent-visible output after the build.
    pub mirrored_documents: usize,
    /// Withheld-image stubs present after the build.
    pub withheld_images: usize,
    /// Files skipped because their content hash was unchanged.
    pub unchanged_documents: usize,
    /// Files (re)processed because they were new or changed.
    pub changed_documents: usize,
    /// Documents quarantined after the build (absent from the mirror).
    pub quarantined_documents: usize,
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
    /// Confidence floor for publishing to the mirror (HCV2-11). Extraction
    /// below this value or any resolved detection below it is quarantined.
    pub mirror_min_confidence: f32,
}

impl Pipeline {
    /// Build or incrementally refresh the agent-visible mirror as Markdown
    /// files in a separate tree. The content-hash cache skips re-extraction
    /// and re-tokenization of unchanged files; only changed outputs are
    /// written, each through an atomic rename. Uncertain documents are kept
    /// out of the mirror and recorded in trusted state until a steward clears
    /// them (HCV2-11, issue #12).
    pub fn build_mirror(&self, mirror_root: &Path) -> Result<MirrorBuildReport> {
        let mirror_root = if mirror_root.is_absolute() {
            mirror_root.to_path_buf()
        } else {
            std::env::current_dir()?.join(mirror_root)
        };
        validate_mirror_root(self.store.root(), &mirror_root)?;
        if mirror_root.exists() && !mirror_root.is_dir() {
            return Err(HavenError::Config("mirror root is not a directory".into()));
        }
        fs::create_dir_all(&mirror_root)?;

        let state_store = self.mirror_state_store();
        let mut state = state_store.load()?;
        let sources = self.scan_mirror_sources()?;
        let mut report = MirrorBuildReport::default();
        let mut present = HashSet::new();
        let floor = self.mirror_min_confidence;

        for source in sources {
            let doc_id = self.store.doc_id_for(&source);
            present.insert(doc_id.clone());
            let hash = self.store.fingerprint(&source)?;
            let previous = state.documents.get(&doc_id).cloned();

            // Unchanged content: reuse the cached result. No extraction, no
            // detection, no tokenization, no namespace mutation.
            if let Some(old) = previous.as_ref() {
                if old.content_hash == hash {
                    let destination = mirror_root.join(&old.mirror_path);
                    if is_withheld_image(&source) {
                        if !destination.exists() {
                            write_atomic(&destination, WITHHELD_IMAGE_TEXT.as_bytes())?;
                        }
                        report.withheld_images += 1;
                        report.unchanged_documents += 1;
                        continue;
                    }
                    if old.quarantined() {
                        // Stay absent even across a restart.
                        remove_if_present(&destination)?;
                        report.quarantined_documents += 1;
                        report.unchanged_documents += 1;
                        continue;
                    }
                    if destination.exists() {
                        report.mirrored_documents += 1;
                        report.unchanged_documents += 1;
                        continue;
                    }
                    // Output deleted, or a steward cleared a quarantined doc:
                    // regenerate from the trusted clean copy without going
                    // back to the raw source.
                    if let Ok(clean) = self.store.clean_text(&doc_id) {
                        write_atomic(&destination, clean.as_bytes())?;
                        report.mirrored_documents += 1;
                        report.unchanged_documents += 1;
                        continue;
                    }
                    // No trusted clean copy (a failed extraction was cleared):
                    // fall through to a one-off reprocessing.
                }
            }

            let relative = source.strip_prefix(self.store.root()).map_err(|_| {
                HavenError::Config("source path escaped the trusted workspace".into())
            })?;
            let destination = self.pseudonymized_mirror_path(relative, &mirror_root)?;
            let mirror_path = mirror_relative(&destination, &mirror_root)?;
            report.changed_documents += 1;

            // Withheld images are stubs: there is nothing to extract or
            // tokenize, and their state is explicitly not applicable.
            if is_withheld_image(&source) {
                write_atomic(&destination, WITHHELD_IMAGE_TEXT.as_bytes())?;
                report.withheld_images += 1;
                state.documents.insert(
                    doc_id.clone(),
                    MirrorDocumentState {
                        doc_id,
                        content_hash: hash,
                        extraction: StageState::not_applicable(),
                        detection: StageState::not_applicable(),
                        tokenization: StageState::not_applicable(),
                        review: ReviewState::NotRequired,
                        mirror_path,
                    },
                );
                continue;
            }

            // Unsupported containers (executables, archives, macro Office
            // formats, iWork packages) fail closed into quarantine with a
            // steward-facing reason; their bytes never reach the mirror.
            if sanitize::is_unsupported_document(&source) {
                remove_if_present(&destination)?;
                report.quarantined_documents += 1;
                state.documents.insert(
                    doc_id.clone(),
                    MirrorDocumentState {
                        doc_id,
                        content_hash: hash,
                        extraction: StageState::new(StageStatus::Failed, "unsupported"),
                        detection: StageState::not_applicable(),
                        tokenization: StageState::not_applicable(),
                        review: ReviewState::Pending {
                            reason: "unsupported_format".to_string(),
                        },
                        mirror_path,
                    },
                );
                continue;
            }

            // Extraction. A failure is quarantine-worthy, never a reason to
            // echo a source path or an engine error into the mirror/API.
            let raw = match self.store.read_raw(&source) {
                Ok(raw) => raw,
                Err(_) => {
                    remove_if_present(&destination)?;
                    report.quarantined_documents += 1;
                    state.documents.insert(
                        doc_id.clone(),
                        MirrorDocumentState {
                            doc_id,
                            content_hash: hash,
                            extraction: StageState::new(
                                StageStatus::Failed,
                                self.store.extractor_name(),
                            ),
                            detection: StageState::not_applicable(),
                            tokenization: StageState::not_applicable(),
                            review: ReviewState::Pending {
                                reason: "extraction_failed".to_string(),
                            },
                            mirror_path,
                        },
                    );
                    continue;
                }
            };
            // HCV2-13 screening: embedded images/attachments become
            // withheld stubs, email headers and HTML metadata are dropped,
            // before detection/tokenization or any downstream copy.
            let raw_text = sanitize::screen(&raw.text);
            let extraction_low = raw.confidence < floor || raw_text.trim().is_empty();
            let mut extraction = StageState::new(
                if extraction_low {
                    StageStatus::LowConfidence
                } else {
                    StageStatus::Ok
                },
                raw.engine.clone(),
            );
            extraction.confidence = Some(raw.confidence);

            // Detection. The weakest resolved span decides whether detection
            // is certain enough to publish; an empty span set is fully sure.
            let detections = resolve_with_manual_priority(self.detector.detect(&raw_text));
            let min_score = detections.iter().map(|d| d.score).fold(1.0f32, f32::min);
            let detection_low = min_score < floor;
            let mut detection = StageState::new(
                if detection_low {
                    StageStatus::LowConfidence
                } else {
                    StageStatus::Ok
                },
                self.detector.name(),
            );
            detection.confidence = Some(min_score);

            // Tokenize into the trusted clean store even when quarantined, so
            // the steward can review consistent state; nothing is published.
            let (clean, entries) = {
                let mut ns = lock(&self.ns);
                let doc = tokenize(&raw_text, &detections, &self.session, &mut ns, now_millis());
                self.ns_store.save(&ns)?;
                (doc.clean_text, doc.entries)
            };
            self.store.save_clean(&doc_id, &clean)?;
            let mut tokenization = StageState::new(StageStatus::Ok, "tokenizer");
            tokenization.placeholders = entries.len();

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
            self.facts.replace_source(&doc_id, &clean);
            self.reindexer.reindex(&[(doc_id.clone(), clean.clone())]);

            let reason = if extraction_low {
                Some("extraction_low_confidence")
            } else if detection_low {
                Some("detection_low_confidence")
            } else {
                None
            };
            let review = match reason {
                Some(reason) => {
                    remove_if_present(&destination)?;
                    report.quarantined_documents += 1;
                    ReviewState::Pending {
                        reason: reason.to_string(),
                    }
                }
                None => {
                    write_atomic(&destination, clean.as_bytes())?;
                    report.mirrored_documents += 1;
                    ReviewState::NotRequired
                }
            };

            state.documents.insert(
                doc_id.clone(),
                MirrorDocumentState {
                    doc_id,
                    content_hash: hash,
                    extraction,
                    detection,
                    tokenization,
                    review,
                    mirror_path,
                },
            );
        }

        // Prune outputs and state for documents that no longer exist in the
        // trusted source tree. This also removes an output left behind by a
        // previous version of a document that is now quarantined.
        for (id, old) in state.documents.iter() {
            if !present.contains(id) {
                remove_if_present(&mirror_root.join(&old.mirror_path))?;
            }
        }
        state.documents.retain(|id, _| present.contains(id));
        state_store.save(&state)?;

        lock(&self.audit).append(
            "system",
            "mirror_build",
            None,
            &json!({
                "mirrored_documents": report.mirrored_documents,
                "withheld_images": report.withheld_images,
                "unchanged_documents": report.unchanged_documents,
                "changed_documents": report.changed_documents,
                "quarantined_documents": report.quarantined_documents,
            }),
        )?;
        Ok(report)
    }

    /// Trusted-side snapshot of per-document stage and review state. Contains
    /// opaque ids, hashes, statuses and pseudonymized paths only.
    pub fn mirror_state(&self) -> Result<crate::mirror_state::MirrorState> {
        self.mirror_state_store().load()
    }

    /// Clear one quarantined document after an authenticated steward decision
    /// (the credential check lives in the gateway route). The clearance is
    /// written to trusted state and the document is published immediately if
    /// its trusted clean copy is available.
    pub fn clear_quarantine(&self, mirror_root: &Path, doc_id: &str, actor: &str) -> Result<()> {
        let mirror_root = if mirror_root.is_absolute() {
            mirror_root.to_path_buf()
        } else {
            std::env::current_dir()?.join(mirror_root)
        };
        validate_mirror_root(self.store.root(), &mirror_root)?;
        let state_store = self.mirror_state_store();
        let mut state = state_store.load()?;
        let document = state
            .documents
            .get_mut(doc_id)
            .ok_or_else(|| HavenError::NotFound(doc_id.to_string()))?;
        if !document.quarantined() {
            return Err(HavenError::Config(
                "document is not quarantined".to_string(),
            ));
        }
        document.review = ReviewState::Cleared {
            by: actor.to_string(),
            at_ms: now_millis(),
        };
        if document.publishable() {
            if let Ok(clean) = self.store.clean_text(doc_id) {
                write_atomic(&mirror_root.join(&document.mirror_path), clean.as_bytes())?;
            }
        }
        state_store.save(&state)?;
        lock(&self.audit).append(
            actor,
            "quarantine_clear",
            Some(doc_id),
            &json!({ "doc_id": doc_id }),
        )?;
        Ok(())
    }

    fn mirror_state_store(&self) -> MirrorStateStore {
        MirrorStateStore::new(self.store.root())
    }

    fn scan_mirror_sources(&self) -> Result<Vec<PathBuf>> {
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
                } else if self.store.supported(&source)
                    || is_withheld_image(&source)
                    || sanitize::is_unsupported_document(&source)
                {
                    sources.push(source);
                }
            }
        }
        sources.sort();
        Ok(sources)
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

/// Remove a mirror output if it is present. Symlinks are never followed
/// (startup rejects them), and a stale directory is removed wholesale.
fn remove_if_present(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.is_dir() {
                fs::remove_dir_all(path)?;
            } else {
                fs::remove_file(path)?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Store the mirror output path relative to its root, validating that it
/// cannot escape that root when replayed after a restart.
fn mirror_relative(destination: &Path, mirror_root: &Path) -> Result<String> {
    let relative = destination
        .strip_prefix(mirror_root)
        .map_err(|_| HavenError::Config("mirror output escaped the configured root".into()))?;
    let rendered = relative.to_string_lossy().into_owned();
    if !safe_relative(&rendered) {
        return Err(HavenError::Config(
            "mirror output path is not a safe relative path".into(),
        ));
    }
    Ok(rendered)
}
