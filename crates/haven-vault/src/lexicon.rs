//! Encrypted, matter-scoped steward lexicon (HCV2-09).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use haven_common::error::{HavenError, Result};
use haven_common::model::{Detection, EntityKind, Recognizer};

use crate::crypto::Cipher;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LexiconStatus {
    Candidate,
    Confirmed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LexiconEntry {
    pub id: String,
    pub kind: EntityKind,
    pub role: String,
    pub canonical: String,
    pub aliases: Vec<String>,
    pub status: LexiconStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LexiconSnapshot {
    pub matter: String,
    pub revision: u64,
    pub entries: Vec<LexiconEntry>,
}

impl LexiconSnapshot {
    fn empty(matter: &str) -> Self {
        Self {
            matter: matter.to_string(),
            revision: 0,
            entries: Vec::new(),
        }
    }
}

pub struct LexiconStore {
    matter: String,
    path: PathBuf,
    cipher: Box<dyn Cipher>,
    state: RwLock<LexiconSnapshot>,
}

impl LexiconStore {
    pub fn open(dir: &Path, matter: &str, cipher: Box<dyn Cipher>) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!(
            "{}.lexicon",
            hex::encode(Sha256::digest(matter.as_bytes()))
        ));
        let snapshot = if path.exists() {
            let blob = std::fs::read(&path)?;
            let plain = cipher.decrypt(&blob)?;
            let snapshot: LexiconSnapshot =
                serde_json::from_slice(&plain).map_err(HavenError::Json)?;
            if snapshot.matter != matter {
                return Err(HavenError::Config(
                    "lexicon matter does not match its store key".into(),
                ));
            }
            snapshot
        } else {
            LexiconSnapshot::empty(matter)
        };
        Ok(Self {
            matter: matter.to_string(),
            path,
            cipher,
            state: RwLock::new(snapshot),
        })
    }

    pub fn snapshot(&self) -> Result<LexiconSnapshot> {
        self.state
            .read()
            .map(|state| state.clone())
            .map_err(|_| HavenError::Config("lexicon lock poisoned".into()))
    }

    pub fn create_candidate(
        &self,
        kind: EntityKind,
        role: String,
        canonical: String,
        aliases: Vec<String>,
    ) -> Result<LexiconEntry> {
        let (role, canonical, aliases) = validate_fields(role, canonical, aliases)?;
        let key = format!(
            "{}\0{:?}\0{}\0{}",
            self.matter,
            kind,
            role,
            normalize(&canonical).value
        );
        let id = hex::encode(Sha256::digest(key.as_bytes()))[..24].to_string();
        let entry = LexiconEntry {
            id,
            kind,
            role,
            canonical,
            aliases,
            status: LexiconStatus::Candidate,
        };
        let mut result = entry.clone();
        self.mutate(|snapshot| {
            if let Some(existing) = snapshot.entries.iter_mut().find(|item| item.id == entry.id) {
                // Idempotent candidate creation must never demote a steward's
                // confirmed entry back to candidate.
                result = existing.clone();
            } else {
                snapshot.entries.push(entry.clone());
            }
        })?;
        Ok(result)
    }

    pub fn update_candidate(
        &self,
        id: &str,
        kind: EntityKind,
        role: String,
        canonical: String,
        aliases: Vec<String>,
    ) -> Result<LexiconEntry> {
        let (role, canonical, aliases) = validate_fields(role, canonical, aliases)?;
        let mut updated = None;
        self.mutate(|snapshot| {
            if let Some(entry) = snapshot.entries.iter_mut().find(|item| item.id == id) {
                entry.kind = kind;
                entry.role = role.clone();
                entry.canonical = canonical.clone();
                entry.aliases = aliases.clone();
                // Every edit needs steward review again, including an edit to
                // an entry that was previously confirmed.
                entry.status = LexiconStatus::Candidate;
                updated = Some(entry.clone());
            }
        })?;
        updated.ok_or_else(|| HavenError::NotFound(format!("lexicon entry {id}")))
    }

    pub fn confirm(&self, id: &str) -> Result<LexiconEntry> {
        let mut updated = None;
        self.mutate(|snapshot| {
            if let Some(entry) = snapshot.entries.iter_mut().find(|item| item.id == id) {
                entry.status = LexiconStatus::Confirmed;
                updated = Some(entry.clone());
            }
        })?;
        updated.ok_or_else(|| HavenError::NotFound(format!("lexicon entry {id}")))
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let mut removed = false;
        self.mutate(|snapshot| {
            let before = snapshot.entries.len();
            snapshot.entries.retain(|entry| entry.id != id);
            removed = snapshot.entries.len() != before;
        })?;
        if removed {
            Ok(())
        } else {
            Err(HavenError::NotFound(format!("lexicon entry {id}")))
        }
    }

    /// Detects both candidate and confirmed aliases. Candidates are marked in
    /// the manifest and are tokenized just like confirmed entries, so neither
    /// can leave the gateway as clear text.
    pub fn detect(&self, text: &str) -> Vec<Detection> {
        let snapshot = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        detect_aliases(text, &snapshot.entries)
    }

    /// Return a path safe for agent and UI responses. Source paths remain
    /// unchanged on disk for re-ingest, while known matter aliases are
    /// replaced in each response using the same normalization as text scans.
    pub fn sanitize_path(&self, path: &str) -> String {
        let snapshot = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut detections = detect_aliases(path, &snapshot.entries);
        detections.sort_by(|left, right| {
            right
                .start
                .cmp(&left.start)
                .then_with(|| right.end.cmp(&left.end))
        });
        let mut sanitized = path.to_string();
        let mut preceding_start = path.len();
        for detection in detections {
            if detection.end > preceding_start {
                continue;
            }
            let entry_id = match &detection.recognizer {
                Recognizer::LexiconCandidate(id) | Recognizer::LexiconConfirmed(id) => id,
                _ => continue,
            };
            let Some(entry) = snapshot.entries.iter().find(|entry| &entry.id == entry_id) else {
                continue;
            };
            let replacement = format!("<{}_lex_{}>", entry.kind.label(), entry.id);
            if detection.end <= sanitized.len()
                && sanitized.is_char_boundary(detection.start)
                && sanitized.is_char_boundary(detection.end)
            {
                sanitized.replace_range(detection.start..detection.end, &replacement);
                preceding_start = detection.start;
            }
        }
        sanitized
    }

    fn mutate(&self, edit: impl FnOnce(&mut LexiconSnapshot)) -> Result<()> {
        let mut current = self
            .state
            .write()
            .map_err(|_| HavenError::Config("lexicon lock poisoned".into()))?;
        let mut next = current.clone();
        edit(&mut next);
        next.revision = next.revision.saturating_add(1);
        let bytes = serde_json::to_vec(&next).map_err(HavenError::Json)?;
        let encrypted = self.cipher.encrypt(&bytes)?;
        let temporary = self
            .path
            .with_extension(format!("lexicon.tmp.{}", std::process::id()));
        std::fs::write(&temporary, encrypted)?;
        if let Err(error) = std::fs::rename(&temporary, &self.path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(HavenError::Io(error));
        }
        *current = next;
        Ok(())
    }
}

fn validate_fields(
    role: String,
    canonical: String,
    aliases: Vec<String>,
) -> Result<(String, String, Vec<String>)> {
    let role = role.trim().to_string();
    let canonical = canonical.trim().to_string();
    if role.is_empty() || canonical.is_empty() {
        return Err(HavenError::Config(
            "lexicon role and canonical value must be non-empty".into(),
        ));
    }
    let mut seen = HashSet::new();
    let mut clean = Vec::new();
    for alias in std::iter::once(canonical.clone()).chain(aliases) {
        let alias = alias.trim().to_string();
        if alias.is_empty() {
            continue;
        }
        let key = normalize(&alias).value;
        if !key.is_empty() && seen.insert(key) {
            clean.push(alias);
        }
    }
    if clean.is_empty() {
        return Err(HavenError::Config(
            "lexicon entry has no usable aliases".into(),
        ));
    }
    Ok((role, canonical, clean))
}

#[derive(Default)]
struct NormalizedText {
    value: String,
    source_spans: Vec<(usize, usize)>,
}

fn normalize(text: &str) -> NormalizedText {
    let mut result = NormalizedText::default();
    for (start, ch) in text.char_indices() {
        let end = start + ch.len_utf8();
        if is_combining_mark(ch) {
            continue;
        }
        let folded = fold_char(ch);
        let mut wrote = false;
        for folded_char in folded.chars() {
            if folded_char.is_alphanumeric() {
                result.value.push(folded_char);
                result.source_spans.push((start, end));
                wrote = true;
            } else if !result.value.is_empty() && !result.value.ends_with(' ') {
                result.value.push(' ');
                result.source_spans.push((start, end));
            }
        }
        if !wrote && !result.value.is_empty() && !result.value.ends_with(' ') {
            result.value.push(' ');
            result.source_spans.push((start, end));
        }
    }
    while result.value.ends_with(' ') {
        result.value.pop();
        result.source_spans.pop();
    }
    result
}

fn fold_char(ch: char) -> String {
    let mut out = String::new();
    for lower in ch.to_lowercase() {
        let folded = match lower {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
            'ç' | 'ć' | 'č' => "c",
            'ď' | 'đ' => "d",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
            'ğ' | 'ģ' => "g",
            'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' => "i",
            'ł' => "l",
            'ñ' | 'ń' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => "o",
            'ř' => "r",
            'ś' | 'š' | 'ş' => "s",
            'ť' | 'ţ' => "t",
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => "u",
            'ý' | 'ÿ' => "y",
            'ž' | 'ź' | 'ż' => "z",
            'œ' => "oe",
            'æ' => "ae",
            'ß' => "ss",
            other => {
                out.push(other);
                continue;
            }
        };
        out.push_str(folded);
    }
    out
}

fn is_combining_mark(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff)
}

fn alias_patterns(alias: &str) -> Vec<String> {
    let normalized = normalize(alias).value;
    if normalized.is_empty() {
        return Vec::new();
    }
    let mut words: Vec<&str> = normalized.split_whitespace().collect();
    while words.first().is_some_and(|word| is_title(word)) {
        words.remove(0);
    }
    while words.last().is_some_and(|word| is_title(word)) {
        words.pop();
    }
    if words.is_empty() {
        return Vec::new();
    }
    let forward = words.join(" ");
    let mut patterns = vec![forward.clone()];
    if words.len() >= 2 && words.len() <= 4 {
        let reverse = words.iter().rev().copied().collect::<Vec<_>>().join(" ");
        if reverse != forward {
            patterns.push(reverse);
        }
    }
    patterns
}

fn is_title(word: &str) -> bool {
    matches!(
        word,
        "me" | "maitre"
            | "mr"
            | "mrs"
            | "mme"
            | "mlle"
            | "madame"
            | "monsieur"
            | "dr"
            | "docteur"
            | "prof"
            | "professeur"
    )
}

fn detect_aliases(text: &str, entries: &[LexiconEntry]) -> Vec<Detection> {
    let normalized = normalize(text);
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for entry in entries {
        for alias in &entry.aliases {
            for pattern in alias_patterns(alias) {
                for (offset, _) in normalized.value.match_indices(&pattern) {
                    let end = offset + pattern.len();
                    let before_ok = offset == 0 || normalized.value.as_bytes()[offset - 1] == b' ';
                    let after_ok = end == normalized.value.len()
                        || normalized.value.as_bytes().get(end) == Some(&b' ');
                    if !before_ok || !after_ok || pattern.is_empty() {
                        continue;
                    }
                    let first = normalized.value[..offset].chars().count();
                    let last = normalized.value[..end].chars().count();
                    if first >= normalized.source_spans.len() || last == 0 {
                        continue;
                    }
                    let start = normalized.source_spans[first].0;
                    let finish = normalized.source_spans[last - 1].1;
                    if !seen.insert((entry.id.clone(), start, finish)) {
                        continue;
                    }
                    let recognizer = match entry.status {
                        LexiconStatus::Candidate => Recognizer::LexiconCandidate(entry.id.clone()),
                        LexiconStatus::Confirmed => Recognizer::LexiconConfirmed(entry.id.clone()),
                    };
                    found.push(Detection {
                        kind: entry.kind,
                        start,
                        end: finish,
                        score: if entry.status == LexiconStatus::Confirmed {
                            1.0
                        } else {
                            0.9
                        },
                        recognizer,
                    });
                }
            }
        }
    }
    found
}

/// Shared handle used by the detector and steward API. Mutations become
/// visible to subsequent `detect` calls as soon as the encrypted write lands.
pub type SharedLexicon = Arc<LexiconStore>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::PlainCipher;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "haven-lexicon-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ))
    }

    #[test]
    fn path_aliases_are_normalized_and_survive_reopen() {
        let dir = temp_dir();
        let store = LexiconStore::open(&dir, "matter-a", Box::new(PlainCipher)).expect("open");
        let entry = store
            .create_candidate(
                EntityKind::Person,
                "client".into(),
                "Élodie Martin".into(),
                vec!["Maître Martin, Élodie".into()],
            )
            .expect("candidate");

        let path = "/workspace/MARTIN-ELODIE/contrat.txt";
        let expected = format!("/workspace/<Name_lex_{}>/contrat.txt", entry.id);
        assert_eq!(store.sanitize_path(path), expected);

        drop(store);
        let reopened = LexiconStore::open(&dir, "matter-a", Box::new(PlainCipher)).expect("reopen");
        assert_eq!(reopened.sanitize_path(path), expected);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
