//! The vault (PRD chapters 7 and 8): encrypted restore manifests and the
//! hash-chained audit log. These are the crown-jewel stores - everything
//! here errs on the side of refusing rather than guessing.

pub mod audit;
pub mod crypto;
pub mod lexicon;
pub mod manifest;
pub mod namespace;

pub use audit::{AuditLog, AuditRecord};
pub use crypto::{Cipher, PlainCipher, XChaChaCipher};
pub use lexicon::{LexiconEntry, LexiconSnapshot, LexiconStatus, LexiconStore};
pub use manifest::{Manifest, ManifestEntry, ManifestStore};
pub use namespace::{fresh_nonce, NamespaceStore};
