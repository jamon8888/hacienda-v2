//! The vault (PRD chapters 7 and 8): encrypted restore manifests and the
//! hash-chained audit log. These are the crown-jewel stores - everything
//! here errs on the side of refusing rather than guessing.

pub mod audit;
pub mod crypto;
pub mod manifest;

pub use audit::{AuditLog, AuditRecord};
pub use crypto::{Cipher, PlainCipher, XChaChaCipher};
pub use manifest::{Manifest, ManifestEntry, ManifestStore};
