//! Matter-scoped, persistent placeholder namespaces (R24 / HCV2-06).
//!
//! A namespace is identified by an opaque matter id and a persisted random
//! nonce. Tokens minted for one matter carry both, so a token from another
//! matter can never be confused with one from this matter. When the nonce is
//! empty the namespace runs in *legacy compatibility* mode and mints the
//! original `<Name_0>`-style tokens (used by the unconfigured default matter
//! and by existing call sites).
//!
//! Literal source text that already looks like a token is escaped on the way
//! into the clean view (`<hvn:...>` becomes `<ESC hvn:...>`), and unescaped on
//! restore, so token-shaped source text round-trips exactly and can never be
//! mistaken for a minted placeholder.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::{HavenError, Result};
use crate::model::{placeholder, EntityKind};

/// Tag that opens every scoped token.
pub const TOKEN_TAG: &str = "hvn";
/// Exact opening bytes of a scoped token envelope. Anything with this shape
/// that is not an issued token is refused on the restore path.
pub const TOKEN_PREFIX: &str = "<hvn:";

/// True if `s` has the opening shape of a scoped token (well-formed or not).
pub fn is_token_shaped(s: &str) -> bool {
    s.starts_with(TOKEN_PREFIX)
}
/// Private-use marker inserted directly after `<` to escape a literal token.
pub const ESCAPE: char = '\u{E000}';

/// One minted (kind, original, index) triple. Stable, serde-friendly form of
/// the namespace so it can be persisted and replayed verbatim on restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespaceRecord {
    pub kind: EntityKind,
    pub original: String,
    pub index: u32,
}

/// Persisted snapshot of a namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespaceState {
    pub matter: String,
    pub nonce: String,
    pub records: Vec<NamespaceRecord>,
}

#[derive(Debug)]
pub struct SessionNS {
    matter: String,
    nonce: String,
    next: HashMap<EntityKind, u32>,
    map: HashMap<(EntityKind, String), u32>,
    by_token: HashMap<String, (EntityKind, u32)>,
}

impl SessionNS {
    /// Legacy in-memory namespace: no matter, no nonce, `<Name_0>` tokens.
    pub fn new() -> Self {
        Self::with_identity(String::new(), String::new())
    }

    /// A matter-scoped namespace. An empty `nonce` selects legacy tokens.
    pub fn with_identity(matter: impl Into<String>, nonce: impl Into<String>) -> Self {
        Self {
            matter: matter.into(),
            nonce: nonce.into(),
            next: HashMap::new(),
            map: HashMap::new(),
            by_token: HashMap::new(),
        }
    }

    /// Rebuild a namespace from persisted state, refusing inconsistent data.
    pub fn from_state(state: NamespaceState) -> Result<Self> {
        let mut ns = Self::with_identity(state.matter, state.nonce);
        for rec in state.records {
            let tok = ns.token(rec.kind, rec.index);
            if ns.by_token.contains_key(&tok) {
                return Err(HavenError::Namespace(format!(
                    "duplicate token {tok} in persisted namespace"
                )));
            }
            let key = (rec.kind, rec.original.clone());
            if ns.map.contains_key(&key) {
                return Err(HavenError::Namespace(format!(
                    "duplicate original for {:?} in persisted namespace",
                    rec.kind
                )));
            }
            let next = rec.index.saturating_add(1);
            ns.next
                .entry(rec.kind)
                .and_modify(|n| *n = (*n).max(next))
                .or_insert(next);
            ns.by_token.insert(tok, (rec.kind, rec.index));
            ns.map.insert(key, rec.index);
        }
        Ok(ns)
    }

    /// Persistable snapshot; records are sorted for deterministic files.
    pub fn state(&self) -> NamespaceState {
        let mut records: Vec<NamespaceRecord> = self
            .map
            .iter()
            .map(|((kind, original), index)| NamespaceRecord {
                kind: *kind,
                original: original.clone(),
                index: *index,
            })
            .collect();
        records.sort_by(|a, b| {
            (a.kind.label(), a.index, &a.original).cmp(&(b.kind.label(), b.index, &b.original))
        });
        NamespaceState {
            matter: self.matter.clone(),
            nonce: self.nonce.clone(),
            records,
        }
    }

    pub fn matter(&self) -> &str {
        &self.matter
    }

    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    pub fn is_legacy(&self) -> bool {
        self.nonce.is_empty()
    }

    /// The exact token for a kind/index in this namespace.
    pub fn token(&self, kind: EntityKind, index: u32) -> String {
        if self.nonce.is_empty() {
            return placeholder(kind, index);
        }
        format!(
            "<{}:{}:{}:{}_{}>",
            TOKEN_TAG,
            matter_tag(&self.matter),
            self.nonce,
            kind.label(),
            index
        )
    }

    /// Mint (or recall) the token for one original value.
    pub fn mint(&mut self, kind: EntityKind, original: &str) -> (String, u32) {
        let key = (kind, original.to_string());
        if let Some(idx) = self.map.get(&key) {
            return (self.token(kind, *idx), *idx);
        }
        let idx = self.next.get(&kind).copied().unwrap_or(0);
        self.next.insert(kind, idx + 1);
        self.map.insert(key, idx);
        let tok = self.token(kind, idx);
        self.by_token.insert(tok.clone(), (kind, idx));
        (tok, idx)
    }

    /// True if `s` is a well-formed scoped token, independent of the issued
    /// set. Used both to escape literal source text and to refuse altered or
    /// partial tokens on the restore path.
    pub fn is_token(s: &str) -> bool {
        let inner = s
            .strip_prefix('<')
            .and_then(|x| x.strip_prefix(TOKEN_TAG))
            .and_then(|x| x.strip_prefix(':'))
            .and_then(|x| x.strip_suffix('>'));
        let inner = match inner {
            Some(v) => v,
            None => return false,
        };
        let mut parts = inner.split(':');
        let (tag, nonce, tail) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(t), Some(n), Some(tail), None) => (t, n, tail),
            _ => return false,
        };
        if tag.len() != 8 || !tag.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        if nonce.is_empty() || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let (label, index) = match tail.split_once('_') {
            Some(v) => v,
            None => return false,
        };
        EntityKind::from_label(label).is_some() && index.parse::<u32>().is_ok()
    }

    /// Escape token-shaped literals in a chunk of source text. Literal escape
    /// markers are doubled first so they survive the round trip unambiguously.
    pub fn escape_literals(chunk: &str) -> String {
        let doubled: String = chunk
            .chars()
            .flat_map(|c| {
                if c == ESCAPE {
                    vec![ESCAPE, ESCAPE]
                } else {
                    vec![c]
                }
            })
            .collect();
        let bytes = doubled.as_bytes();
        let mut out = String::with_capacity(doubled.len());
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'<' && is_token_shaped(&doubled[i..]) {
                // Escape every token-shaped envelope, well-formed or not, so
                // even a malformed literal round-trips exactly and can never
                // be mistaken for an issued token on restore.
                out.push('<');
                out.push(ESCAPE);
                i += 1;
                continue;
            }
            let c = doubled[i..].chars().next().expect("char boundary");
            out.push(c);
            i += c.len_utf8();
        }
        out
    }

    /// Reverse [`Self::escape_literals`] without touching minted tokens.
    pub fn unescape(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == ESCAPE {
                if chars.peek() == Some(&ESCAPE) {
                    chars.next();
                    out.push(ESCAPE);
                }
                // otherwise this marker escaped a literal token: drop it
            } else {
                out.push(c);
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

impl Default for SessionNS {
    fn default() -> Self {
        Self::new()
    }
}

/// Short, non-reversible label for a matter, embedded in scoped tokens so a
/// token is visibly bound to its matter even if two nonces ever coincide. The
/// nonce carries the real entropy; this is only a fast, dependency-free tag.
pub fn matter_tag(matter: &str) -> String {
    let mut h: u32 = 0x811c9dc5;
    for b in matter.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    format!("{h:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indices_are_per_kind_and_consistent() {
        let mut ns = SessionNS::new();
        let (email, e_idx) = ns.mint(EntityKind::Email, "ada@example.invalid");
        let (person, p_idx) = ns.mint(EntityKind::Person, "Ada Example");
        let (iban, i_idx) = ns.mint(EntityKind::Iban, "GB82WEST12345698765432");
        assert_eq!(email, "<Email_0>");
        assert_eq!(person, "<Name_0>");
        assert_eq!(iban, "<Iban_0>");
        assert_eq!((e_idx, p_idx, i_idx), (0, 0, 0));
        let (again, a_idx) = ns.mint(EntityKind::Email, "ada@example.invalid");
        assert_eq!(again, "<Email_0>");
        assert_eq!(a_idx, 0);
        let (second, s_idx) = ns.mint(EntityKind::Person, "Grace Hopper");
        assert_eq!(second, "<Name_1>");
        assert_eq!(s_idx, 1);
        assert_eq!(ns.len(), 4);
        assert!(!ns.is_empty());
    }

    #[test]
    fn scoped_tokens_are_bound_to_matter_and_nonce() {
        let mut a = SessionNS::with_identity("matter-a", "aaaa1111bbbb2222");
        let mut b = SessionNS::with_identity("matter-b", "cccc3333dddd4444");
        let (ta, _) = a.mint(EntityKind::Person, "Ada Example");
        let (tb, _) = b.mint(EntityKind::Person, "Ada Example");
        assert_ne!(ta, tb);
        assert!(ta.contains(&matter_tag("matter-a")));
        assert!(ta.contains("aaaa1111bbbb2222"));
        assert!(SessionNS::is_token(&ta));
        assert!(SessionNS::is_token(&tb));
        assert!(
            !SessionNS::is_token("<Name_0>"),
            "legacy tokens are not scoped tokens"
        );
    }

    #[test]
    fn state_round_trip_preserves_tokens_and_counters() {
        let mut ns = SessionNS::with_identity("m", "abcd1234abcd1234");
        let (first, _) = ns.mint(EntityKind::Person, "Ada Example");
        let (second, _) = ns.mint(EntityKind::Email, "ada@example.invalid");
        let snapshot = ns.state();
        let bytes = serde_json::to_vec(&snapshot).expect("serialize");
        let mut loaded =
            SessionNS::from_state(serde_json::from_slice(&bytes).expect("parse")).expect("load");
        assert_eq!(loaded.mint(EntityKind::Person, "Ada Example").0, first);
        assert_eq!(
            loaded.mint(EntityKind::Email, "ada@example.invalid").0,
            second
        );
        // a fresh original continues the persisted per-kind counter
        assert_eq!(
            loaded.mint(EntityKind::Person, "Grace Hopper").0,
            ns.token(EntityKind::Person, 1)
        );
    }

    #[test]
    fn from_state_refuses_inconsistent_state() {
        let state = NamespaceState {
            matter: "m".into(),
            nonce: "abcd1234abcd1234".into(),
            records: vec![
                NamespaceRecord {
                    kind: EntityKind::Person,
                    original: "A".into(),
                    index: 0,
                },
                NamespaceRecord {
                    kind: EntityKind::Person,
                    original: "B".into(),
                    index: 0,
                },
            ],
        };
        assert!(SessionNS::from_state(state).is_err());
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
