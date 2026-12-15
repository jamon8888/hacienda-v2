//! Encryption at rest for the vault (PRD chapter 7).
//!
//! File format for `XChaChaCipher`: magic `HVEN1` + 24-byte XNonce +
//! XChaCha20-Poly1305 ciphertext. `PlainCipher` exists only for tests and
//! explicit dev mode; it writes `PLAIN1` + cleartext so it is obvious.

use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
use chacha20poly1305::{Key, XChaCha20Poly1305};
use sha2::{Digest, Sha256};

use haven_common::error::{HavenError, Result};

const MAGIC: &[u8; 5] = b"HVEN1";
const PLAIN_MAGIC: &[u8; 6] = b"PLAIN1";
const NONCE_LEN: usize = 24;

pub trait Cipher: Send + Sync {
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>>;
    fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>>;
}

/// Dev-only passthrough; never used when a passphrase is configured.
pub struct PlainCipher;

impl Cipher for PlainCipher {
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(PLAIN_MAGIC.len() + plaintext.len());
        out.extend_from_slice(PLAIN_MAGIC);
        out.extend_from_slice(plaintext);
        Ok(out)
    }

    fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>> {
        if blob.len() < PLAIN_MAGIC.len() || &blob[..PLAIN_MAGIC.len()] != PLAIN_MAGIC {
            return Err(HavenError::Crypto);
        }
        Ok(blob[PLAIN_MAGIC.len()..].to_vec())
    }
}

pub struct XChaChaCipher {
    cipher: XChaCha20Poly1305,
}

impl XChaChaCipher {
    /// M1 note: the key derivation here is SHA-256 over a domain-separated
    /// passphrase and salt. The PRD (chapter 7 / roadmap M4) replaces this
    /// with argon2id plus OS-keychain wrapping; the file format already
    /// carries a magic so re-wrapping stays possible.
    pub fn from_passphrase(passphrase: &str, salt: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"HAVEN-vault-key-v1");
        hasher.update(passphrase.as_bytes());
        hasher.update(salt);
        let key = hasher.finalize();
        Self {
            cipher: XChaCha20Poly1305::new(Key::from_slice(&key)),
        }
    }
}

impl Cipher for XChaChaCipher {
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ct = self
            .cipher
            .encrypt(&nonce, plaintext)
            .map_err(|_| HavenError::Crypto)?;
        let mut out = Vec::with_capacity(MAGIC.len() + NONCE_LEN + ct.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(nonce.as_slice());
        out.extend_from_slice(&ct);
        Ok(out)
    }

    fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>> {
        if blob.len() < MAGIC.len() + NONCE_LEN || &blob[..MAGIC.len()] != MAGIC {
            return Err(HavenError::Crypto);
        }
        let nonce =
            chacha20poly1305::XNonce::from_slice(&blob[MAGIC.len()..MAGIC.len() + NONCE_LEN]);
        let ct = &blob[MAGIC.len() + NONCE_LEN..];
        self.cipher
            .decrypt(nonce, ct)
            .map_err(|_| HavenError::Crypto)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_encrypt_decrypt() {
        let c = XChaChaCipher::from_passphrase("correct horse", b"salt-42");
        let pt = b"{\"entries\": []}".to_vec();
        let blob = c.encrypt(&pt).expect("encrypt");
        assert_ne!(&blob[..5], b"PLAIN1");
        assert_eq!(c.decrypt(&blob).expect("decrypt"), pt);
    }

    #[test]
    fn wrong_passphrase_fails_closed() {
        let a = XChaChaCipher::from_passphrase("one", b"salt");
        let b = XChaChaCipher::from_passphrase("two", b"salt");
        let blob = a.encrypt(b"secret").expect("encrypt");
        assert!(b.decrypt(&blob).is_err());
    }

    #[test]
    fn plain_cipher_marks_cleartext() {
        let blob = PlainCipher.encrypt(b"hi").expect("encrypt");
        assert_eq!(&blob[..6], b"PLAIN1");
        assert_eq!(PlainCipher.decrypt(&blob).expect("decrypt"), b"hi");
    }
}
