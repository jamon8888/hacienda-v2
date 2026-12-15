//! Append-only, hash-chained audit log (PRD chapter 8: repudiation control).
//!
//! Each record commits to the previous record's hash, so on-disk tampering
//! is detectable by `verify()`. One JSONL line per record.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use haven_common::error::{HavenError, Result};

const GENESIS: &str = "GENESIS";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub seq: u64,
    /// Unix epoch milliseconds (no chrono dependency in M1).
    pub ts: u64,
    pub actor: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// The full JSON payload: keeps the journal self-contained so an
    /// exported bundle is readable without side-channel data.
    pub payload: serde_json::Value,
    pub prev_hash: String,
    pub hash: String,
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

impl AuditRecord {
    fn compute_hash(&self) -> String {
        let doc = self.doc.as_deref().unwrap_or("-");
        sha256_hex(
            format!(
                "{}|{}|{}|{}|{}|{}|{}",
                self.seq,
                self.ts,
                self.actor,
                self.action,
                doc,
                // serde_json::Value's Display IS the canonical compact JSON
                self.payload,
                self.prev_hash
            )
            .as_bytes(),
        )
    }

    /// Canonical fields that must not be altered after the fact.
    fn integrity_ok(&self) -> bool {
        self.hash == self.compute_hash()
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct AuditLog {
    path: PathBuf,
    last: Option<AuditRecord>,
}

impl AuditLog {
    /// Open (or create) the log and verify the existing chain on load.
    pub fn open(path: &Path) -> Result<Self> {
        let mut last: Option<AuditRecord> = None;
        if path.exists() {
            let file = File::open(path)?;
            for (idx, line) in BufReader::new(file).lines().enumerate() {
                let line = line?;
                if line.trim().is_empty() {
                    continue;
                }
                let rec: AuditRecord =
                    serde_json::from_str(&line).map_err(|_| HavenError::AuditChainBroken {
                        seq: (idx + 1) as u64,
                    })?;
                if !rec.integrity_ok() {
                    return Err(HavenError::AuditChainBroken { seq: rec.seq });
                }
                let expected_prev = last.as_ref().map(|l| l.hash.as_str()).unwrap_or(GENESIS);
                if rec.prev_hash != expected_prev {
                    return Err(HavenError::AuditChainBroken { seq: rec.seq });
                }
                last = Some(rec);
            }
        }
        Ok(AuditLog {
            path: path.to_path_buf(),
            last,
        })
    }

    /// Append one record; the payload hash commits to the JSON payload.
    pub fn append(
        &mut self,
        actor: &str,
        action: &str,
        doc: Option<&str>,
        payload: &serde_json::Value,
    ) -> Result<AuditRecord> {
        let seq = self.last.as_ref().map(|l| l.seq + 1).unwrap_or(1);
        let rec = AuditRecord {
            seq,
            ts: now_millis(),
            actor: actor.to_string(),
            action: action.to_string(),
            doc: doc.map(str::to_string),
            payload: payload.clone(),
            prev_hash: self
                .last
                .as_ref()
                .map(|l| l.hash.clone())
                .unwrap_or_else(|| GENESIS.to_string()),
            hash: String::new(),
        };
        let rec = AuditRecord {
            hash: rec.compute_hash(),
            ..rec
        };

        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(
            file,
            "{}",
            serde_json::to_string(&rec).map_err(HavenError::Json)?
        )?;
        self.last = Some(rec.clone());
        Ok(rec)
    }

    /// Records in order; used by GET /v1/audit and by tests.
    pub fn records(&self) -> Result<Vec<AuditRecord>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let file = File::open(&self.path)?;
        let mut out = Vec::new();
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            out.push(serde_json::from_str(&line).map_err(HavenError::Json)?);
        }
        Ok(out)
    }

    /// Full-chain verification over the on-disk file.
    pub fn verify(path: &Path) -> Result<()> {
        AuditLog::open(path).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "haven-audit-{tag}-{}-{}.jsonl",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ))
    }

    #[test]
    fn append_and_verify_chain() {
        let path = tmp_path("ok");
        let mut log = AuditLog::open(&path).expect("open");
        log.append(
            "system",
            "ingest",
            Some("doc1"),
            &json!({"placeholders": 3}),
        )
        .expect("append");
        log.append("user", "annotate", Some("doc1"), &json!({"kind": "person"}))
            .expect("append");
        log.append("user", "restore", None, &json!({"n": 1}))
            .expect("append");
        AuditLog::verify(&path).expect("chain valid");
        let recs = log.records().expect("records");
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[2].seq, 3);
    }

    #[test]
    fn tampering_is_detected() {
        let path = tmp_path("tamper");
        let mut log = AuditLog::open(&path).expect("open");
        log.append("system", "ingest", None, &json!({"a": 1}))
            .expect("append");
        log.append("system", "ingest", None, &json!({"a": 2}))
            .expect("append");
        // Simulate an attacker editing the first record's payload in place.
        let body = std::fs::read_to_string(&path).expect("read");
        let tampered = body.replace("\"a\":1", "\"a\":999");
        std::fs::write(&path, tampered).expect("write");
        assert!(AuditLog::verify(&path).is_err(), "tampered chain must fail");
    }
}
