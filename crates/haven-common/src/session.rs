//! Per-session placeholder namespace (PRD chapter 5.3).
//!
//! The same (kind, original) pair always mints the same placeholder within
//! a session, so an agent that sees `<Name_3>` twice knows both are the
//! same person - and restore stays consistent. Indices are per kind:
//! the first person is `<Name_0>`, the first email is `<Email_0>`, etc.

use std::collections::HashMap;

use crate::model::{placeholder, EntityKind};

#[derive(Debug, Default)]
pub struct SessionNS {
    next: HashMap<EntityKind, u32>,
    map: HashMap<(EntityKind, String), u32>,
}

impl SessionNS {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mint (or recall) the placeholder for one original value.
    pub fn mint(&mut self, kind: EntityKind, original: &str) -> (String, u32) {
        let key = (kind, original.to_string());
        if let Some(idx) = self.map.get(&key) {
            return (placeholder(kind, *idx), *idx);
        }
        let counter = self.next.entry(kind).or_insert(0);
        let idx = *counter;
        *counter += 1;
        self.map.insert(key, idx);
        (placeholder(kind, idx), idx)
    }

    /// Number of distinct placeholders minted so far.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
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
        // same original -> same placeholder, no new index
        let (again, a_idx) = ns.mint(EntityKind::Email, "ada@example.invalid");
        assert_eq!(again, "<Email_0>");
        assert_eq!(a_idx, 0);
        // a second distinct person gets <Name_1>
        let (second, s_idx) = ns.mint(EntityKind::Person, "Grace Hopper");
        assert_eq!(second, "<Name_1>");
        assert_eq!(s_idx, 1);
        assert_eq!(ns.len(), 4);
        assert!(!ns.is_empty());
    }
}
