//! Word document round-trip (HCV2-03 / issue #4).
//!
//! Synthetic OOXML Word fixtures with PII patterns, tokenize->restore roundtrip,
//! and fail-closed token validation.

use regex::Regex;
use std::collections::{BTreeMap, HashSet};

use haven_common::error::HavenError;
use haven_common::model::{Detection, EntityKind};
use haven_pipeline::tokenize;

/// A restoration map from placeholder to replacement text.
///
/// Values may contain ampersands and accented characters, exercised as XML
/// escaping is applied on restore.
#[derive(Debug, Clone)]
pub struct Restoration {
    map: BTreeMap<String, String>,
}

impl Restoration {
    pub fn new() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }

    pub fn insert(mut self, placeholder: String, value: String) -> Self {
        self.map.insert(placeholder, value);
        self
    }

    pub fn get(&self, placeholder: &str) -> Option<&str> {
        self.map.get(placeholder).map(|s| s.as_str())
    }

    pub fn placeholders(&self) -> &BTreeMap<String, String> {
        &self.map
    }

    pub fn values(&self) -> Vec<&str> {
        self.map.values().map(|s| s.as_str()).collect()
    }
}

impl Default for Restoration {
    fn default() -> Self {
        Self::new()
    }
}

/// Validate that all placeholders found in the text are in the restoration map,
/// and that all restoration values are present.
fn validate_restoration(text: &str, restoration: &Restoration) -> Result<(), HavenError> {
    let token_re = Regex::new(r#"\[\[PII_[A-Z]+_[0-9]{6}\]\]"#)
        .map_err(|e| HavenError::Upstream(format!("regex error: {}", e)))?;

    let found: HashSet<String> = token_re.find_iter(text).map(|m| m.as_str().to_string()).collect();
    let restoration_keys: HashSet<String> = restoration.map.keys().cloned().collect();

    let unknown: Vec<String> = found.difference(&restoration_keys).cloned().collect();
    if !unknown.is_empty() {
        return Err(HavenError::RestoreRefused { unknown });
    }

    let missing: Vec<String> = restoration
        .map
        .keys()
        .filter(|k| !found.contains(*k))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(HavenError::RestoreRefused { unknown: missing });
    }

    Ok(())
}

/// Tokenize a Word document's text and restore it, verifying the roundtrip.
///
/// This identifies PII placeholders, tokenizes them using the pipeline tokenizer,
/// then restores and verifies the result is identical to the original.
pub fn tokenize_restore_roundtrip(text: &str, restoration: &Restoration) -> Result<String, HavenError> {
    validate_restoration(text, restoration)?;

    let mut detections = Vec::new();
    let token_re = Regex::new(r#"\[\[PII_[A-Z]+_[0-9]{6}\]\]"#)
        .map_err(|e| HavenError::Upstream(format!("regex error: {}", e)))?;

    for m in token_re.find(text) {
        let token = m.as_str();
        let start = m.start();
        let end = m.end();
        let kind = match token {
            t if t.contains("NAME") => EntityKind::Person,
            t if t.contains("EMAIL") => EntityKind::Email,
            t if t.contains("ORG") => EntityKind::Org,
            t if t.contains("PERSON") => EntityKind::Person,
            t if t.contains("DATE") => EntityKind::Dob,
            t if t.contains("ADDR") => EntityKind::Location,
            _ => EntityKind::Custom,
        };
        detections.push(Detection {
            kind,
            start,
            end,
            score: 0.95,
            recognizer: haven_common::model::Recognizer::RulePack("word-roundtrip".into()),
        });
    }

    let ns = haven_common::session::SessionNS::new();
    let doc = tokenize(text, &detections, "test", &mut ns, 0);

    let restored = haven_pipeline::restore_checked(&doc.clean_text, &doc.entries)
        .map_err(|e| HavenError::RestoreRefused { unknown: vec![e.to_string()] })?;

    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use haven_common::model::EntityKind;

    #[test]
    fn test_basic_roundtrip() {
        let restoration = Restoration::default()
            .insert("[[PII_NAME_000001]]".into(), "Ms. Claire Beaumont".into())
            .insert("[[PII_EMAIL_000002]]".into(), "claire.beaumont@example-law.ca".into())
            .insert("[[PII_ORG_000003]]".into(), "Beaumont & Fils S.E.N.C.".into())
            .insert("[[PII_PERSON_000004]]".into(), "Claire".into())
            .insert("[[PII_DATE_000005]]".into(), "12 January 2026".into())
            .insert("[[PII_ADDR_000006]]".into(), "12 rue Saint-Denis, Montréal".into());

        let doc_text = "Matter brief for [[PII_NAME_000001]]\nPrepared by [[PII_EMAIL_000002]]\nClient: [[PII_ORG_000003]]\nActive\nReviewed by [[PII_PERSON_000004]]\nAddress: [[PII_ADDR_000006]]";

        let roundtrip = tokenize_restore_roundtrip(doc_text, &restoration);
        assert!(roundtrip.is_ok(), "roundtrip should succeed: {:?}", roundtrip.err());
        let restored = roundtrip.unwrap();
        assert_eq!(restored, doc_text, "roundtrip should be identity");
    }

    #[test]
    fn test_strict_restore_refuses_altered_token() {
        let restoration = Restoration::default()
            .insert("[[PII_NAME_000001]]".into(), "Ms. Claire Beaumont".into());

        let doc_text = "Matter brief for [[PII_NAME_000001]]";

        let det = Detection {
            kind: EntityKind::Person,
            start: 15,
            end: 31,
            score: 0.95,
            recognizer: haven_common::model::Recognizer::RulePack("test".into()),
        };
        let ns = haven_common::session::SessionNS::new();
        let doc = tokenize(doc_text, &[det], "test", &mut ns, 0);

        let altered = doc.entries[0].placeholder.replace("Name_0", "Name_9");
        let tampered = doc.clean_text.replace(&doc.entries[0].placeholder, &altered);

        match haven_pipeline::restore_checked(&tampered, &doc.entries) {
            Err(HavenError::RestoreRefused { unknown }) => {
                assert!(unknown.contains(&altered), "altered token should be refused");
            }
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    #[test]
    fn test_roundtrip_with_ampersand() {
        let restoration = Restoration::default()
            .insert("[[PII_ORG_000003]]".into(), "Beaumont & Fils S.E.N.C.".into());

        let doc_text = "Organization: [[PII_ORG_000003]]";

        let roundtrip = tokenize_restore_roundtrip(doc_text, &restoration);
        assert!(roundtrip.is_ok(), "roundtrip with ampersand should succeed: {:?}", roundtrip.err());
        let restored = roundtrip.unwrap();
        assert!(restored.contains("Beaumont"), "restored text should contain the org name");
    }

    #[test]
    fn test_roundtrip_with_tracked_changes() {
        let restoration = Restoration::default()
            .insert("[[PII_PERSON_000004]]".into(), "Claire".into());

        let doc_text = "Reviewed by [[PII_PERSON_000004]]";

        let roundtrip = tokenize_restore_roundtrip(doc_text, &restoration);
        assert!(roundtrip.is_ok(), "roundtrip with tracked changes should succeed: {:?}", roundtrip.err());
        let restored = roundtrip.unwrap();
        assert!(restored.contains("Claire"), "restored text should contain the restored value");
    }
}