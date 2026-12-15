//! Tokenizer and restorer - the gaze contract (PRD 5.3), hardened for R24.
//!
//! Resolved spans become tokens minted by a matter-scoped [`SessionNS`]. Literal
//! source text that looks like a token is escaped before it enters the clean
//! view, so it round-trips exactly. The strict restorer refuses a whole text
//! if any token-shaped substring is unknown, altered or partial - it never
//! guesses which original a damaged token meant.

use std::collections::HashMap;
use std::collections::HashSet;

use haven_common::error::{HavenError, Result};
use haven_common::model::{Detection};
use haven_common::session::{is_token_shaped, SessionNS, ESCAPE};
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
        clean.push_str(&SessionNS::escape_literals(&text[cursor..d.start]));
        let original = text[d.start..d.end].to_string();
        // Legacy mode: mint a fresh token for each occurrence
        let (new_ph, _) = ns.mint(d.kind, &original);
        clean.push_str(&new_ph);
        entries.push(ManifestEntry {
            placeholder: new_ph,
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
    use haven_common::model::EntityKind;

    fn person(text: &str, start: usize) -> Detection {
        Detection {
            kind: EntityKind::Person,
            start,
            end: start + text.len(),
            score: 0.95,
            recognizer: haven_common::model::Recognizer::RulePack("test".into()),
        }
    }

    #[test]
    fn minted_token_matches_manifest_placeholder_in_scoped_mode() {
        let mut ns = SessionNS::with_identity("m", "abcd1234abcd1234");
        let doc = tokenize(
            "Mail Ada Example",
            &[person("Ada Example", 5)],
            "s",
            &mut ns,
            0,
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
            &[person("Ada Example", 0)],
            "s",
            &mut ns,
            0,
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

    #[test]
    fn literal_token_is_escaped_and_round_trips() {
        let ns = SessionNS::with_identity("m", "abcd1234abcd1234");
        let token = ns.token(EntityKind::Person, 0);
        let source = format!("quote {token} literally and also <Name_0> plain");
        let escaped = SessionNS::escape_literals(&source);
        assert!(
            escaped.contains(&format!("<{ESCAPE}{}", &token[1..])),
            "token literal escaped"
        );
        assert!(escaped.contains("<Name_0>"), "legacy-shaped text untouched");
        assert_eq!(SessionNS::unescape(&escaped), source, "exact round trip");

        // a minted token inserted by the tokenizer is NOT escaped
        let clean = format!("{}{}", SessionNS::escape_literals("quote "), token);
        assert!(
            SessionNS::is_token(&clean[6..]),
            "minted token stays literal"
        );
    }

    #[test]
    fn altered_or_partial_tokens_are_not_accepted() {
        let ns = SessionNS::with_identity("m", "abcd1234abcd1234");
        let token = ns.token(EntityKind::Person, 0);
        assert!(SessionNS::is_token(&token));
        assert!(
            !SessionNS::is_token(&token.replace("Name", "Nope")),
            "altered label"
        );
        assert!(
            !SessionNS::is_token(&token.replace("abcd1234", "abzz1234")),
            "altered nonce"
        );
        assert!(
            !SessionNS::is_token(&token[..token.len() - 1]),
            "partial token"
        );
        // A foreign-matter token is grammatically well formed; the issued-set
        // check (not the grammar) is what refuses it on restore.
        assert!(SessionNS::is_token(
            "<hvn:ffffffff:abcd1234abcd1234:Name_0>"
        ));
    }
}