//! Tokenizer and restorer - the gaze contract in miniature (PRD 5.3):
//! resolved spans become per-session placeholders; restore replaces exactly
//! those placeholders back with their originals.

use haven_common::model::{placeholder, Detection};
use haven_common::session::SessionNS;
use haven_vault::manifest::ManifestEntry;

pub struct CleanDoc {
    pub clean_text: String,
    pub entries: Vec<ManifestEntry>,
}

/// Tokenize `text` given resolved, non-overlapping detections.
///
/// Offsets are byte offsets (regex `find_iter` and `str::find` both yield
/// char-boundary-safe positions, so slicing here is safe).
pub fn tokenize(
    text: &str,
    detections: &[Detection],
    session: &str,
    ns: &mut SessionNS,
    now: u64,
) -> CleanDoc {
    let mut ordered: Vec<&Detection> = detections.iter().collect();
    ordered.sort_by_key(|d| d.start);
    let mut clean = String::with_capacity(text.len());
    let mut entries = Vec::with_capacity(ordered.len());
    let mut cursor = 0usize;
    for d in ordered {
        if d.start < cursor || d.end > text.len() {
            continue; // defensive: overlapping or out-of-range spans are dropped
        }
        clean.push_str(&text[cursor..d.start]);
        let original = text[d.start..d.end].to_string();
        let (ph, idx) = ns.mint(d.kind, &original);
        clean.push_str(&ph);
        entries.push(ManifestEntry {
            placeholder: placeholder(d.kind, idx),
            kind: d.kind,
            recognizer: d.recognizer.clone(),
            original,
            start: d.start,
            end: d.end,
            session: session.to_string(),
            created_at: now,
        });
        cursor = d.end;
    }
    clean.push_str(&text[cursor..]);
    CleanDoc {
        clean_text: clean,
        entries,
    }
}

/// Restore originals into a clean text. Only entries' placeholders are
/// replaced, never anything else; unknown placeholders simply pass through
/// (manifest-level refusal is enforced in `ManifestStore::restore`).
///
/// Known limitation (documented in the PRD risk register): if the source
/// text itself contains a placeholder-shaped literal like `<Name_0>`, the
/// naive replace cannot distinguish it from a minted token. M2 hardens
/// this with delimited, session-scoped token formats.
pub fn restore(clean_text: &str, entries: &[ManifestEntry]) -> String {
    let mut out = clean_text.to_string();
    for e in entries {
        if out.contains(&e.placeholder) {
            out = out.replace(&e.placeholder, &e.original);
        }
    }
    out
}
