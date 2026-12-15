//! Versioned restore manifests (PRD chapter 7).
//!
//! Manifests are immutable per version: an annotation or re-scan produces
//! version n+1, so a restore is always evaluated against the exact version
//! the agent's output was produced under. `restore` refuses unknown
//! placeholders outright - forgery-by-guessing never yields data.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use haven_common::error::{HavenError, Result};
use haven_common::model::{EntityKind, Recognizer};

use crate::crypto::Cipher;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub placeholder: String,
    pub kind: EntityKind,
    pub recognizer: Recognizer,
    pub original: String,
    /// Byte offsets into the source document text.
    pub start: usize,
    pub end: usize,
    pub session: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub session: String,
    pub doc_id: String,
    pub version: u32,
    pub entries: Vec<ManifestEntry>,
}

pub struct ManifestStore {
    dir: PathBuf,
    cipher: Box<dyn Cipher>,
}

impl ManifestStore {
    pub fn new(dir: &Path, cipher: Box<dyn Cipher>) -> Self {
        let store = ManifestStore {
            dir: dir.to_path_buf(),
            cipher,
        };
        let _ = std::fs::create_dir_all(&store.dir);
        store
    }

    fn path(&self, session: &str, doc_id: &str, version: u32) -> PathBuf {
        self.dir
            .join(session)
            .join(format!("{doc_id}.v{version}.manifest"))
    }

    pub fn save(&self, manifest: &Manifest) -> Result<PathBuf> {
        let path = self.path(&manifest.session, &manifest.doc_id, manifest.version);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let plain = serde_json::to_vec(manifest).map_err(HavenError::Json)?;
        std::fs::write(&path, self.cipher.encrypt(&plain)?)?;
        Ok(path)
    }

    pub fn load(&self, session: &str, doc_id: &str, version: u32) -> Result<Manifest> {
        let path = self.path(session, doc_id, version);
        if !path.exists() {
            return Err(HavenError::NotFound(format!(
                "manifest {session}/{doc_id}.v{version}"
            )));
        }
        let blob = std::fs::read(&path)?;
        let plain = self.cipher.decrypt(&blob)?;
        serde_json::from_slice(&plain).map_err(HavenError::Json)
    }

    /// Highest stored version for a document, if any.
    pub fn latest_version(&self, session: &str, doc_id: &str) -> Result<Option<u32>> {
        let dir = self.dir.join(session);
        if !dir.exists() {
            return Ok(None);
        }
        let mut max: Option<u32> = None;
        for entry in std::fs::read_dir(&dir)? {
            let name = entry?.file_name().to_string_lossy().to_string();
            let prefix = format!("{doc_id}.v");
            let suffix = ".manifest";
            if let Some(rest) = name
                .strip_prefix(prefix.as_str())
                .and_then(|r| r.strip_suffix(suffix))
            {
                if let Ok(v) = rest.parse::<u32>() {
                    max = Some(max.map_or(v, |m| m.max(v)));
                }
            }
        }
        Ok(max)
    }

    /// Restore the requested placeholders; unknown ones are refused (never
    /// guessed), mirroring the gaze contract.
    pub fn restore(
        &self,
        session: &str,
        doc_id: &str,
        version: u32,
        requested: &[String],
    ) -> Result<BTreeMap<String, String>> {
        let manifest = self.load(session, doc_id, version)?;
        let known: HashMap<&str, &str> = manifest
            .entries
            .iter()
            .map(|e| (e.placeholder.as_str(), e.original.as_str()))
            .collect();
        let unknown: Vec<String> = requested
            .iter()
            .filter(|p| !known.contains_key(p.as_str()))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            return Err(HavenError::RestoreRefused { unknown });
        }
        let mut out = BTreeMap::new();
        for p in requested {
            if let Some(original) = known.get(p.as_str()) {
                out.insert(p.clone(), (*original).to_string());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{PlainCipher, XChaChaCipher};
    use haven_common::model::EntityKind;

    fn store(tag: &str, cipher: Box<dyn Cipher>) -> ManifestStore {
        let dir = std::env::temp_dir().join(format!("haven-manifest-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        ManifestStore::new(&dir, cipher)
    }

    fn entry(ph: &str, original: &str) -> ManifestEntry {
        ManifestEntry {
            placeholder: ph.to_string(),
            kind: EntityKind::Person,
            recognizer: Recognizer::RulePack("test".into()),
            original: original.to_string(),
            start: 0,
            end: original.len(),
            session: "sess".into(),
            created_at: 0,
        }
    }

    #[test]
    fn save_load_roundtrip_with_encryption() {
        let s = store("enc", Box::new(XChaChaCipher::from_passphrase("pw", b"s")));
        let m = Manifest {
            session: "sess".into(),
            doc_id: "doc1".into(),
            version: 1,
            entries: vec![entry("<Name_0>", "Ada Example")],
        };
        s.save(&m).expect("save");
        let loaded = s.load("sess", "doc1", 1).expect("load");
        assert_eq!(loaded.entries[0].original, "Ada Example");
        // on-disk bytes must not contain the original
        let raw = std::fs::read(s.path("sess", "doc1", 1)).expect("raw");
        assert!(!raw.windows(4).any(|w| w == b"Ada "));
    }

    #[test]
    fn restore_refuses_unknown_placeholders() {
        let s = store("refuse", Box::new(PlainCipher));
        let m = Manifest {
            session: "sess".into(),
            doc_id: "doc2".into(),
            version: 1,
            entries: vec![entry("<Name_0>", "Ada Example")],
        };
        s.save(&m).expect("save");
        let ok = s
            .restore("sess", "doc2", 1, &["<Name_0>".into()])
            .expect("restore");
        assert_eq!(ok.get("<Name_0>").map(String::as_str), Some("Ada Example"));
        let err = s
            .restore("sess", "doc2", 1, &["<Name_0>".into(), "<Name_9>".into()])
            .expect_err("must refuse");
        match err {
            HavenError::RestoreRefused { unknown } => assert_eq!(unknown, vec!["<Name_9>"]),
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn versions_are_discovered() {
        let s = store("versions", Box::new(PlainCipher));
        for v in 1..=3u32 {
            s.save(&Manifest {
                session: "sess".into(),
                doc_id: "doc3".into(),
                version: v,
                entries: vec![],
            })
            .expect("save");
        }
        assert_eq!(s.latest_version("sess", "doc3").expect("latest"), Some(3));
    }
}
