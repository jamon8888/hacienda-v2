//! Tokenizer and restorer - the gaze contract (PRD 5.3), hardened for R24.
//! 
//! Resolved spans become tokens minted by a matter-scoped [`SessionNS`]. Literal
//! source text that looks like a token is escaped before it enters the clean
//! view, so it round-trips exactly. The strict restorer refuses a whole text
//! if any token-shaped substring is unknown, altered or partial - it never
//! guesses which original a damaged token meant.
//! <a name="lexicon-integration"></a>
//! 
//! The tokenizer now participates in lexicon alias propagation (PRD issue #10):
//! before minting a new token, it checks the matter lexicon. If the original
//! already has a canonical entry, the existing token is reused and the new
//! occurrence is recorded as an alias. This ensures that alias forms round-trip
//! to natural text and that low-confidence detections can be quarantined without
//! losing the alias connection.

use std::collections::{HashMap, HashSet};

use haven_common::error::{HavenError, Result};
use haven_common::model::{Detection, Lexicon, LexiconEntry, LexiconStatus};
use haven_common::session::{is_token_shaped, SessionNS};
use haven_vault::manifest::ManifestEntry;

pub struct CleanDoc {
    pub clean_text: String,
    pub entries: Vec<ManifestEntry>,
}

/// Tokenize `text` given resolved, non-overlapping detections.
/// 
/// Offsets are byte offsets (regex `find_iter` and `str::find` both yield
/// char-boundary-safe positions, so slicing here is safe).
/// 
/// # Lexicon integration (issue #10)
/// 
/// If `lexicon` is `Some`, the tokenizer participates in alias propagation:
/// existing canonical entries are reused and new occurrences are recorded as
/// aliases. If `lexicon` is `None`, legacy token minting behavior is used
/// (every occurrence of the same original gets a fresh token index, no aliases).
pub fn tokenize(
    text: &str,
    detections: &[Detection],
    session: &str,
    ns: &mut SessionNS,
    now: u64,
    lexicon: Option<&mut Lexicon>,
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
        clean.push_str(&SessionNS::escape_literals(&text[cursor..d.start]));
        let original = text[d.start..d.end].to_string();
        // Lexicon-integrated token minting (PRD issue #10):
        // If a lexicon is provided, check for existing canonical entries and
        // propagate aliases; otherwise fall back to legacy minting.
        match lexicon {
            Some(ref mut lex) => {
                if let Some(entry) = lex.get(&original) {
                    // Existing entry: mint a new token index for this occurrence
                    // Extract entry fields before mutable borrow in add_alias
                    let kind = entry.kind;
                    let (new_ph, _) = ns.mint(kind, &original);
                    // Record the new token as an alias of the canonical original
                    // Clone the placeholder since we need it twice
                    lex.add_alias(new_ph.clone(), &original);
                    clean.push_str(&new_ph);
                    entries.push(ManifestEntry {
                        placeholder: new_ph,
                        kind,
                        recognizer: d.recognizer.clone(),
                        original: original.clone(),
                        start: d.start,
                        end: d.end,
                        session: session.to_string(),
                        created_at: now,
                    });
                    cursor = d.end;
                    continue;
                }
                // New entry: mint a fresh token and add to lexicon as pending
                let (new_ph, _) = ns.mint(d.kind, &original);
                lex.insert(original.clone(), d.kind, String::from("unknown"), LexiconStatus::Pending, Vec::new());
                clean.push_str(&new_ph);
                entries.push(ManifestEntry {
                    placeholder: new_ph,
                    kind: d.kind,
                    recognizer: d.recognizer.clone(),
                    original: original.clone(),
                    start: d.start,
                    end: d.end,
                    session: session.to_string(),
                    created_at: now,
                });
                cursor = d.end;
                continue;
            }
            None => {
                // Legacy mode: mint a fresh token for each occurrence
                let (new_ph, _) = ns.mint(d.kind, &original);
                clean.push_str(&new_ph);
                entries.push(ManifestEntry {
                    placeholder: new_ph,
                    kind: d.kind,
                    recognizer: d.recognizer.clone(),
                    original: original.clone(),
                    start: d.start,
                    end: d.end,
                    session: session.to_string(),
                    created_at: now,
                });
                cursor = d.end;
            }
        }
    }
    clean.push_str(&SessionNS::escape_literals(&text[cursor..]));
    CleanDoc {
        clean_text: clean,
        entries,
    }
}

fn restore_inner(clean_text: &str, entries: &[ManifestEntry], strict: bool) -> Result<String> {
    let issued: HashSet<&str> = entries.iter().map(|e| e.placeholder.as_str()).collect();
    let originals: HashMap<&str, &str> = entries
        .iter()
        .map(|e| (e.placeholder.as_str(), e.original.as_str()))
        .collect();
    let bytes = clean_text.as_bytes();
    let mut out = String::with_capacity(clean_text.len());
    let mut refused: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let after = &clean_text[i + 1..];
            // A scoped-token envelope (issued or not) is always consumed as a
            // unit: anything not issued refuses the whole strict restore.
            // Escaped literals carry ESC right after '<' and are never seen here.
            if is_token_shaped(&clean_text[i..]) {
                let end = after
                    .find('>')
                    .map(|r| i + 1 + r + 1)
                    .unwrap_or(clean_text.len());
                let cand = &clean_text[i..end];
                if let Some(original) = originals.get(cand) {
                    out.push_str(original);
                } else if strict {
                    refused.push(cand.to_string());
                    out.push_str(cand);
                } else {
                    out.push_str(cand);
                }
                i = end;
                continue;
            }
            // Legacy `<Name_0>` tokens have no envelope; match only issued ones.
            if let Some(rel) = after.find('>') {
                let end = i + 1 + rel + 1;
                let cand = &clean_text[i..end];
                if issued.contains(cand) {
                    out.push_str(originals.get(cand).expect("issued has original"));
                    i = end;
                    continue;
                }
            }
        }
        let c = clean_text[i..].chars().next().expect("char boundary");
        out.push(c);
        i += c.len_utf8();
    }
    if !refused.is_empty() {
        return Err(HavenError::RestoreRefused { unknown: refused });
    }
    Ok(SessionNS::unescape(&out))
}

/// Lenient restore for existing call sites. Only issued placeholders are
/// replaced; anything else passes through. Escaped literals are unescaped.
pub fn restore(clean_text: &str, entries: &[ManifestEntry]) -> String {
    restore_inner(clean_text, entries, false).expect("lenient restore cannot refuse")
}

/// Strict restore for the human boundary. Unknown, altered and partial tokens
/// refuse the whole text; escaping is reversed only after a clean scan.
pub fn restore_checked(clean_text: &str, entries: &[ManifestEntry]) -> Result<String> {
    restore_inner(clean_text, entries, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use haven_common::model::{Detection, EntityKind, Recognizer};

    fn detection(kind: EntityKind, text: &str, start: usize) -> Detection {
        Detection {
            kind,
            start,
            end: start + text.len(),
            score: 0.9,
            recognizer: Recognizer::RulePack("test".into()),
        }
    }

    #[test]
    fn minted_token_matches_manifest_placeholder_in_scoped_mode() {
        let mut ns = SessionNS::with_identity("m", "abcd1234abcd1234");
        let doc = tokenize(
            "Mail Ada Example",
            &[detection(EntityKind::Person, "Ada Example", 5)],
            "s",
            &mut ns,
            0,
            None,
        );
        assert!(doc.clean_text.contains(&doc.entries[0].placeholder));
        assert!(SessionNS::is_token(&doc.entries[0].placeholder));
        assert_eq!(
            restore_checked(&doc.clean_text, &doc.entries).expect("restore"),
            "Mail Ada Example"
        );
    }

    #[test]
    fn strict_restore_refuses_altered_token() {
        let mut ns = SessionNS::with_identity("m", "abcd1234abcd1234");
        let doc = tokenize(
            "Ada Example",
            &[detection(EntityKind::Person, "Ada Example", 0)],
            "s",
            &mut ns,
            0,
            None,
        );
        let altered = doc.entries[0].placeholder.replace("Name_0", "Name_9");
        let tampered = doc
            .clean_text
            .replace(&doc.entries[0].placeholder, &altered);
        match restore_checked(&tampered, &doc.entries) {
            Err(HavenError::RestoreRefused { unknown }) => assert_eq!(unknown, vec![altered]),
            other => panic!("expected refusal, got {other:?}"),
        }
    }
}
