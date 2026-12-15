//! Shared types, errors and configuration for HAVEN (PRD chapter 13).
//!
//! Everything in this crate is deliberately dependency-light: it is the
//! vocabulary every other crate speaks - entity kinds, detections,
//! placeholder namespaces and the haven.toml config model.

pub mod config;
pub mod error;
pub mod model;
pub mod session;

pub use error::{HavenError, Result};
pub use model::{Detection, EntityKind, Lexicon, Recognizer};
pub use session::{matter_tag, NamespaceRecord, NamespaceState, SessionNS, ESCAPE, TOKEN_TAG};
