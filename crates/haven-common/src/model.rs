//! Entity model shared by detectors, the tokenizer and manifests.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

/// A lexicon entry stores an entity term, its type/role, candidate status,
/// and all known aliases. The lexicon is the authoritative source for
/// entity matching — it covers case, accents, order, titles, initials,
/// hyphenation, elisions, and can flag low-confidence detections for
/// quarantine until review (PRD issue #10).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LexiconEntry {
    /// The canonical original value (lowercased, normalized for matching)
    pub original: String,
    /// The entity kind/type (Person, Org, Location, etc.)
    pub kind: EntityKind,
    /// Role played by this entity in the matter (party, counsel, company, etc.)
    pub role: String,
    /// Candidate status: confirmed, pending, rejected, quarantined
    pub status: LexiconStatus,
    /// All known alias forms that map to this canonical original
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// Lexicon candidate status follows the recall gap resolution flow (PRD 6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LexiconStatus {
    /// Entity has been confirmed by steward or high-confidence detection
    Confirmed,
    /// Awaiting steward review (low-confidence OCR/detection, issue #10)
    Pending,
    /// Entity was reviewed and explicitly rejected
    Rejected,
    /// Quarantined — low confidence, blocked from reaching the agent
    Quarantined,
}

/// A collection of lexicon entries for a matter.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Lexicon {
    /// Maps normalized original -> LexiconEntry
    entries: BTreeMap<String, LexiconEntry>,
}

impl Lexicon {
    /// Insert or update a lexicon entry. Normalizes the original for lookup.
    pub fn insert(&mut self, original: String, kind: EntityKind, role: String, status: LexiconStatus, aliases: Vec<String>) {
        let normalized = Self::normalize(&original);
        let entry = LexiconEntry {
            original: original.clone(),
            kind,
            role,
            status,
            aliases,
        };
        self.entries.insert(normalized, entry);
    }

    /// Normalize a string for lexicon matching: lowercase, trim, fold accents.
    /// This enables case- and accent-insensitive matching.
    /// Also strips periods for alias matching.
    fn normalize(s: &str) -> String {
        // Trim, lowercase, and fold accents. Also strip periods for alias matching.
        // This enables case- and accent-insensitive matching.
        let lowered = s.trim().to_ascii_lowercase();
        let folded: String = lowered
            .chars()
            .map(|c| {
                // Simple ASCII folding; for production you'd use unicase or ICU
                match c {
                    'á' | 'à' | 'â' | 'ä' => 'a',
                    'é' | 'è' | 'ê' | 'ë' => 'e',
                    'í' | 'ì' | 'î' | 'ï' => 'i',
                    'ó' | 'ò' | 'ô' | 'ö' => 'o',
                    'ú' | 'ù' | 'û' | 'ü' => 'u',
                    'ñ' => 'n',
                    'ç' => 'c',
                    other => other,
                }
            })
            .collect();
        // Strip periods and other punctuation for alias matching
        folded.chars().filter(|c| *c != '.').collect()
    }

    /// Look up an entry by original value (case- and accent-insensitive).
    pub fn get(&self, original: &str) -> Option<&LexiconEntry> {
        let normalized = Self::normalize(original);
        self.entries.get(&normalized)
    }

    /// Get all entries matching a given kind.
    pub fn get_by_kind(&self, kind: EntityKind) -> Vec<&LexiconEntry> {
        self.entries
            .values()
            .filter(|e| e.kind == kind)
            .collect()
    }

    /// Get all confirmed entries.
    pub fn confirmed(&self) -> Vec<&LexiconEntry> {
        self.entries
            .values()
            .filter(|e| e.status == LexiconStatus::Confirmed)
            .collect()
    }

    /// Get all pending/quarantined entries (need review).
    pub fn needs_review(&self) -> Vec<&LexiconEntry> {
        self.entries
            .values()
            .filter(|e| {
                e.status == LexiconStatus::Pending || e.status == LexiconStatus::Quarantined
            })
            .collect()
    }

    /// Add an alias that maps to a canonical original.
    /// Returns true if the alias was new (not previously recorded).
    ///
    /// Returns false if the alias is the same as the canonical original
    /// (case-insensitive), or if the alias already exists.
    pub fn add_alias(&mut self, alias: String, original: &str) -> bool {
        // Cannot add the original itself as an alias (case-insensitive)
        if alias.to_ascii_lowercase() == original.to_ascii_lowercase() {
            return false;
        }
        let alias_normalized = Self::normalize(&alias);
        // Check if this alias already maps to a different original
        for entry in self.entries.values() {
            let mut alias_norm = Vec::new();
            for a in &entry.aliases {
                alias_norm.push(Self::normalize(a));
            }
            if alias_norm.contains(&alias_normalized) {
                return false; // alias already exists
            }
        }
        // Insert the alias mapping
        // We need to find the entry for 'original' and add the alias
        let original_normalized = Self::normalize(original);
        if let Some(entry) = self.entries.get_mut(&original_normalized) {
            entry.aliases.push(alias);
            true
        } else {
            // Alias for an unknown original; create a new entry
            self.insert(
                original.to_string(),
                EntityKind::Person,
                String::from("unknown"),
                LexiconStatus::Pending,
                vec![alias],
            );
            true
        }
    }

    /// Resolve a token/placeholder against the lexicon.
    /// Returns the canonical original if found, or None if not in lexicon.
    /// Tries exact match first, then normalized match.
    pub fn resolve(&self, token: &str) -> Option<&LexiconEntry> {
        // Try exact match first
        if let Some(entry) = self.entries.get(token) {
            return Some(entry);
        }
        // Try normalized match
        let normalized = Self::normalize(token);
        self.entries.get(&normalized)
    }

    /// Get all aliases for a given original value.
    pub fn get_aliases(&self, original: &str) -> Vec<String> {
        if let Some(entry) = self.get(original) {
            entry.aliases.clone()
        } else {
            Vec::new()
        }
    }
}
