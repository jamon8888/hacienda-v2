//! Entity model shared by detectors, the tokenizer and manifests.

use serde::{Deserialize, Serialize};

/// Entity categories HAVEN tracks in v1. GLiNER types map onto these in the
/// anno adapter (PRD chapter 5.2); `Custom` covers user-defined labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Person,
    Org,
    Location,
    Email,
    Phone,
    Iban,
    Dob,
    Siren,
    Siret,
    UsSsn,
    Custom,
}

impl EntityKind {
    /// Short label used in placeholders, mirroring gaze's `<Name_N>` style.
    pub fn label(self) -> &'static str {
        match self {
            EntityKind::Person => "Name",
            EntityKind::Org => "Org",
            EntityKind::Location => "Loc",
            EntityKind::Email => "Email",
            EntityKind::Phone => "Phone",
            EntityKind::Iban => "Iban",
            EntityKind::Dob => "Dob",
            EntityKind::Siren => "Siren",
            EntityKind::Siret => "Siret",
            EntityKind::UsSsn => "UsSsn",
            EntityKind::Custom => "Cust",
        }
    }

    /// Parse a placeholder label ("Name", "Email", ...) back to a kind.
    /// Used by the strict token grammar so an altered label is refused.
    pub fn from_label(s: &str) -> Option<Self> {
        match s {
            "Name" => Some(EntityKind::Person),
            "Org" => Some(EntityKind::Org),
            "Loc" => Some(EntityKind::Location),
            "Email" => Some(EntityKind::Email),
            "Phone" => Some(EntityKind::Phone),
            "Iban" => Some(EntityKind::Iban),
            "Dob" => Some(EntityKind::Dob),
            "Siren" => Some(EntityKind::Siren),
            "Siret" => Some(EntityKind::Siret),
            "UsSsn" => Some(EntityKind::UsSsn),
            "Cust" => Some(EntityKind::Custom),
            _ => None,
        }
    }

    /// Parse a user-facing kind name ("person", "email", ...).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "person" | "name" => Some(EntityKind::Person),
            "org" | "organization" => Some(EntityKind::Org),
            "location" => Some(EntityKind::Location),
            "email" => Some(EntityKind::Email),
            "phone" => Some(EntityKind::Phone),
            "iban" => Some(EntityKind::Iban),
            "dob" | "date_of_birth" => Some(EntityKind::Dob),
            "siren" => Some(EntityKind::Siren),
            "siret" => Some(EntityKind::Siret),
            "us_ssn" | "ssn" | "social_security_number" => Some(EntityKind::UsSsn),
            "custom" => Some(EntityKind::Custom),
            _ => None,
        }
    }
}

/// Where a detection came from. `Manual` outranks everything in overlap
/// resolution (PRD chapter 6.3: the human closes the recall gap).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", content = "detail", rename_all = "snake_case")]
pub enum Recognizer {
    RulePack(String),
    GliNER(String),
    Nym,
    Manual,
}

impl Recognizer {
    /// Manual outranks every automatic recognizer in overlap resolution.
    pub fn rank(&self) -> u8 {
        match self {
            Recognizer::Manual => 0,
            _ => 1,
        }
    }
}

/// A detected PII span with byte offsets into the extracted text
/// (anno contract: every mention points back to its source).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Detection {
    pub kind: EntityKind,
    pub start: usize,
    pub end: usize,
    pub score: f32,
    pub recognizer: Recognizer,
}

/// Mint the placeholder string for a kind and per-session index.
pub fn placeholder(kind: EntityKind, index: u32) -> String {
    format!("<{}_{}>", kind.label(), index)
}
