//! Persistent, matter-scoped namespace store (R24 / HCV2-06).
//!
//! One encrypted file per matter holds the namespace state (matter id, nonce
//! and minted triples). Reopening a matter replays that state, so the same
//! entity keeps its token across scans and across gateway restarts. Matter ids
//! are hashed into the file name and embedded in every token, so two matters
//! can never share a namespace even when they contain the same originals.

use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{AeadCore, OsRng};
use chacha20poly1305::XChaCha20Poly1305;
use sha2::{Digest, Sha256};

use haven_common::error::{HavenError, Result};
use haven_common::session::{NamespaceState, SessionNS};

use crate::crypto::Cipher;

/// 192 bits of fresh entropy for a new matter namespace.
pub fn fresh_nonce() -> String {
    hex::encode(XChaCha20Poly1305::generate_nonce(&mut OsRng))
}

pub struct NamespaceStore {
    dir: PathBuf,
    cipher: Box<dyn Cipher>,
}

impl NamespaceStore {
    pub fn new(dir: &Path, cipher: Box<dyn Cipher>) -> Self {
        let store = NamespaceStore {
            dir: dir.to_path_buf(),
            cipher,
        };
        let _ = std::fs::create_dir_all(&store.dir);
        store
    }

    fn path(&self, matter: &str) -> PathBuf {
        self.dir.join(format!(
            "{}.namespace",
            hex::encode(Sha256::digest(matter.as_bytes()))
        ))
    }

    /// Open the matter's namespace, creating it with `nonce` if absent. The
    /// supplied nonce is ignored when state already exists: the persisted one
    /// wins, which is what makes tokens stable across restarts.
    pub fn open(&self, matter: &str, nonce: String) -> Result<SessionNS> {
        let path = self.path(matter);
        if path.exists() {
            let blob = std::fs::read(&path)?;
            let plain = self.cipher.decrypt(&blob)?;
            let state: NamespaceState = serde_json::from_slice(&plain).map_err(HavenError::Json)?;
            if state.matter != matter {
                return Err(HavenError::Namespace(format!(
                    "namespace file for a different matter: {}",
                    path.display()
                )));
            }
            SessionNS::from_state(state)
        } else {
            let ns = SessionNS::with_identity(matter, nonce);
            self.save(&ns)?;
            Ok(ns)
        }
    }

    /// Persist the current state. Called after every tokenizing operation so
    /// newly minted indices cannot be lost on a crash or restart.
    pub fn save(&self, ns: &SessionNS) -> Result<()> {
        let path = self.path(ns.matter());
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let plain = serde_json::to_vec(&ns.state()).map_err(HavenError::Json)?;
        std::fs::write(&path, self.cipher.encrypt(&plain)?)?;
        Ok(())
    }

    /// Read-only probe used by tests and by startup diagnostics.
    pub fn exists(&self, matter: &str) -> bool {
        self.path(matter).exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::PlainCipher;
    use haven_common::model::EntityKind;

    fn store(tag: &str) -> (PathBuf, NamespaceStore) {
        let dir = std::env::temp_dir().join(format!(
            "haven-namespace-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let s = NamespaceStore::new(&dir, Box::new(PlainCipher));
        (dir, s)
    }

    #[test]
    fn namespace_survives_reopen_with_persisted_nonce() {
        let (_dir, s) = store("restart");
        let mut ns = s.open("matter-a", "aaaa1111bbbb2222".into()).expect("open");
        let (first, _) = ns.mint(EntityKind::Person, "Ada Example");
        s.save(&ns).expect("save");

        // A different nonce argument on reopen is ignored: persisted wins.
        let mut reopened = s
            .open("matter-a", "ffffffffffffffff".into())
            .expect("reopen");
        assert_eq!(reopened.nonce(), "aaaa1111bbbb2222");
        assert_eq!(reopened.mint(EntityKind::Person, "Ada Example").0, first);
        assert!(SessionNS::is_token(&first));
    }

    #[test]
    fn different_matters_never_share_a_namespace() {
        let (_dir, s) = store("isolate");
        let mut a = s
            .open("matter-a", "aaaa1111bbbb2222".into())
            .expect("open a");
        let mut b = s
            .open("matter-b", "cccc3333dddd4444".into())
            .expect("open b");
        let (ta, _) = a.mint(EntityKind::Person, "Ada Example");
        let (tb, _) = b.mint(EntityKind::Person, "Ada Example");
        assert_ne!(ta, tb);
        assert!(SessionNS::is_token(&ta));
        assert_ne!(a.matter(), b.matter());
        assert!(s.exists("matter-a") && s.exists("matter-b"));

        // Fresh instances of each matter still get their own token.
        let mut a2 = s.open("matter-a", "ignored".into()).expect("reopen a");
        assert_eq!(a2.mint(EntityKind::Person, "Ada Example").0, ta);
    }

    #[test]
    fn default_matter_keeps_legacy_tokens() {
        let (_dir, s) = store("legacy");
        let mut ns = s.open("", String::new()).expect("open default");
        let (tok, _) = ns.mint(EntityKind::Email, "ada@example.invalid");
        assert_eq!(tok, "<Email_0>");
        s.save(&ns).expect("save");
        let mut again = s.open("", "unused".into()).expect("reopen");
        assert_eq!(
            again.mint(EntityKind::Email, "ada@example.invalid").0,
            "<Email_0>"
        );
    }

    #[test]
    fn a_foreign_matter_file_is_refused() {
        let (dir, s) = store("foreign");
        let mut other = SessionNS::with_identity("wrong-matter", "abcd1234abcd1234");
        other.mint(EntityKind::Person, "Ada Example");
        let path = s.path("matter-a");
        let plain = serde_json::to_vec(&other.state()).expect("serialize");
        std::fs::write(&path, PlainCipher.encrypt(&plain).expect("encrypt")).expect("write");
        assert!(s.open("matter-a", "abcd1234abcd1234".into()).is_err());
        assert!(dir.exists());
    }

    #[test]
    fn fresh_nonce_is_hex_and_unique() {
        let a = fresh_nonce();
        let b = fresh_nonce();
        assert_ne!(a, b);
        assert_eq!(a.len(), 48); // 24 bytes -> 48 hex chars
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    }
}
