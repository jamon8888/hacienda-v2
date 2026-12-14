//! Detection layer: the `Detector` seam plus deterministic rule packs.
//!
//! The rule packs play the role of gaze's bundled rules (email, phone,
//! IBAN with checksum, ISO dates). The anno/GLiNER adapter implements the
//! same trait, so layering rules + neural + Nym is a composition of
//! `Vec<Box<dyn Detector>>` at the call site.

use regex::Regex;

use haven_common::error::{HavenError, Result};
use haven_common::model::{Detection, EntityKind, Recognizer};

pub trait Detector: Send + Sync {
    fn detect(&self, text: &str) -> Vec<Detection>;
    fn name(&self) -> &'static str;
}

/// IBAN validity per ISO 13616 mod-97 check (adapted from the standard
/// algorithm; validation happens after normalizing away spaces).
pub fn iban_valid(raw: &str) -> bool {
    let clean: String = raw
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let n = clean.len();
    if !(15..=34).contains(&n) || !clean.chars().all(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    let rearranged: String = clean[4..].chars().chain(clean[..4].chars()).collect();
    let mut rem: u32 = 0;
    for ch in rearranged.chars() {
        let v = if ch.is_ascii_digit() {
            (ch as u8 - b'0') as u32
        } else {
            (ch as u8 - b'A' + 10) as u32
        };
        if v >= 10 {
            rem = (rem * 100 + v) % 97;
        } else {
            rem = (rem * 10 + v) % 97;
        }
    }
    rem == 1
}

fn luhn_valid(raw: &str) -> bool {
    let digits: Vec<u32> = raw.chars().filter_map(|c| c.to_digit(10)).collect();
    if digits.len() != raw.chars().filter(|c| c.is_ascii_digit()).count() || digits.is_empty() {
        return false;
    }
    digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, d)| {
            if i % 2 == 1 {
                let doubled = d * 2;
                doubled / 10 + doubled % 10
            } else {
                *d
            }
        })
        .sum::<u32>()
        % 10
        == 0
}

fn dob_context(text: &str, start: usize, end: usize) -> bool {
    let before = &text[..start];
    let after = &text[end..];
    let before = before
        .chars()
        .rev()
        .take(48)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>()
        .to_ascii_lowercase();
    let before = before
        .rsplit([';', ',', '.', '!', '?', '\n'])
        .next()
        .unwrap_or(&before);
    let after = after
        .chars()
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase();
    [
        "born",
        "date of birth",
        "dob",
        "né le",
        "nee le",
        "née le",
        "date de naissance",
    ]
    .iter()
    .any(|cue| before.contains(cue))
        || [" date of birth", " dob", " date de naissance"]
            .iter()
            .any(|cue| after.starts_with(cue))
}

fn phone_context(text: &str, start: usize) -> bool {
    let before = text[..start]
        .chars()
        .rev()
        .take(40)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>()
        .to_ascii_lowercase();
    let before = before
        .rsplit([';', ',', '.', '!', '?', '\n'])
        .next()
        .unwrap_or(&before);
    ["phone", "tel", "telephone", "téléphone", "mobile", "fax"]
        .iter()
        .any(|cue| before.contains(cue))
}

/// Deterministic rule packs. False positives here are near zero by design
/// (format + checksum gated); recall is the neural layer's job.
pub struct RulePacks {
    email: Regex,
    iban: Regex,
    phone: Regex,
    dob: Regex,
    siren: Regex,
    siret: Regex,
    ssn: Regex,
}

impl RulePacks {
    pub fn new() -> Result<Self> {
        Ok(RulePacks {
            email: Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
                .map_err(|e| HavenError::Config(format!("email regex: {e}")))?,
            iban: Regex::new(r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{2,4}){2,8}\b")
                .map_err(|e| HavenError::Config(format!("iban regex: {e}")))?,
            phone: Regex::new(r"(?:\+\d{1,3}[ .-]?)?(?:\(?\d{2,4}\)?[ .-]){2,4}\d{2,4}")
                .map_err(|e| HavenError::Config(format!("phone regex: {e}")))?,
            dob: Regex::new(r"\b(?:(?:19|20)\d{2}[-/](?:0?[1-9]|1[0-2])[-/](?:0?[1-9]|[12]\d|3[01])|(?:0?[1-9]|[12]\d|3[01])[-/](?:0?[1-9]|1[0-2])[-/](?:19|20)\d{2})\b")
                .map_err(|e| HavenError::Config(format!("dob regex: {e}")))?,
            siren: Regex::new(r"\b\d{9}\b").map_err(|e| HavenError::Config(format!("siren regex: {e}")))?,
            siret: Regex::new(r"\b\d{14}\b").map_err(|e| HavenError::Config(format!("siret regex: {e}")))?,
            ssn: Regex::new(r"\b\d{3}-\d{2}-\d{4}\b").map_err(|e| HavenError::Config(format!("ssn regex: {e}")))?,
        })
    }

    fn push(&self, out: &mut Vec<Detection>, text: &str, spec: &PackSpec) {
        for m in spec.re.find_iter(text) {
            if !(spec.validate)(m.as_str()) {
                continue;
            }
            out.push(Detection {
                kind: spec.kind,
                start: m.start(),
                end: m.end(),
                score: spec.score,
                recognizer: Recognizer::RulePack(spec.pack.to_string()),
            });
        }
    }
}

struct PackSpec<'a> {
    kind: EntityKind,
    pack: &'a str,
    score: f32,
    re: &'a Regex,
    validate: &'a dyn Fn(&str) -> bool,
}

impl Detector for RulePacks {
    fn detect(&self, text: &str) -> Vec<Detection> {
        let specs = [
            PackSpec {
                kind: EntityKind::Email,
                pack: "email",
                score: 0.97,
                re: &self.email,
                validate: &|_| true,
            },
            PackSpec {
                kind: EntityKind::Iban,
                pack: "iban",
                score: 0.97,
                re: &self.iban,
                validate: &iban_valid,
            },
            PackSpec {
                kind: EntityKind::Phone,
                pack: "phone",
                score: 0.80,
                re: &self.phone,
                validate: &|s| (9..=15).contains(&s.chars().filter(|c| c.is_ascii_digit()).count()),
            },
            PackSpec {
                kind: EntityKind::Dob,
                pack: "dob",
                score: 0.90,
                re: &self.dob,
                validate: &|_| true,
            },
            PackSpec {
                kind: EntityKind::Siren,
                pack: "siren",
                score: 0.99,
                re: &self.siren,
                validate: &luhn_valid,
            },
            PackSpec {
                kind: EntityKind::Siret,
                pack: "siret",
                score: 0.99,
                re: &self.siret,
                validate: &luhn_valid,
            },
            PackSpec {
                kind: EntityKind::UsSsn,
                pack: "us-ssn",
                score: 0.99,
                re: &self.ssn,
                validate: &|s| {
                    let mut p = s.split('-');
                    let area = p.next().unwrap_or("000").parse::<u16>().unwrap_or(0);
                    let group = p.next().unwrap_or("00").parse::<u8>().unwrap_or(0);
                    let serial = p.next().unwrap_or("0000").parse::<u16>().unwrap_or(0);
                    area != 0 && area != 666 && area < 900 && group != 0 && serial != 0
                },
            },
        ];
        let mut out = Vec::new();
        for spec in &specs {
            self.push(&mut out, text, spec);
        }
        out.retain(|d| match d.kind {
            EntityKind::Dob => dob_context(text, d.start, d.end),
            EntityKind::Phone => {
                text[d.start..d.end].starts_with('+') || phone_context(text, d.start)
            }
            _ => true,
        });
        out
    }

    fn name(&self) -> &'static str {
        "rule-packs"
    }
}

/// Rules + neural ensemble (PRD chapter 5.2: two automatic layers, the
/// human annotation closes the remaining recall gap). The union feeds
/// `resolve_with_manual_priority`, which owns overlap resolution: the
/// longest span wins per region, and on identical spans the kind
/// specificity order applies (a checksummed rule beats a neural guess).
pub struct EnsembleDetector {
    rules: RulePacks,
    neural: Box<dyn Detector>,
}

impl EnsembleDetector {
    pub fn new(neural: Box<dyn Detector>) -> Result<Self> {
        Ok(EnsembleDetector {
            rules: RulePacks::new()?,
            neural,
        })
    }
}

impl Detector for EnsembleDetector {
    fn detect(&self, text: &str) -> Vec<Detection> {
        let mut out = self.rules.detect(text);
        out.extend(self.neural.detect(text));
        out
    }

    fn name(&self) -> &'static str {
        "ensemble(rules+gliner)"
    }
}

/// Specificity order for identical spans: checksummed/format-validated
/// recognizers beat generic digit-run heuristics (a DOB must not surface
/// as a phone).
fn kind_specificity(kind: EntityKind) -> u8 {
    match kind {
        EntityKind::Dob => 0,
        EntityKind::Siren | EntityKind::Siret | EntityKind::UsSsn | EntityKind::Iban => 1,
        EntityKind::Email => 2,
        EntityKind::Phone => 3,
        _ => 4,
    }
}

/// Overlap resolution (PRD chapter 5.3: the resolver picks one candidate
/// per span). Sorts by position, keeps the longest span per region, and
/// lets `Manual` detections shadow any overlapping automatic detection -
/// the human annotation is authoritative. On identical spans the most
/// specific entity kind wins.
pub fn resolve_with_manual_priority(detections: Vec<Detection>) -> Vec<Detection> {
    let (manual, mut auto): (Vec<_>, Vec<_>) = detections
        .into_iter()
        .partition(|d| d.recognizer.rank() == 0);
    auto.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then(b.end.cmp(&a.end))
            .then(a.recognizer.rank().cmp(&b.recognizer.rank()))
            .then(kind_specificity(a.kind).cmp(&kind_specificity(b.kind)))
    });
    let mut kept: Vec<Detection> = Vec::new();
    let mut cursor = 0usize;
    for d in auto {
        if d.start < cursor {
            continue;
        }
        cursor = d.end;
        kept.push(d);
    }
    // Manual spans evict any overlapping automatic spans, then join the set.
    kept.retain(|d| !manual.iter().any(|m| d.start < m.end && m.start < d.end));
    kept.extend(manual);
    kept.sort_by_key(|d| d.start);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iban_checksum_accepts_valid_rejects_invalid() {
        // A syntactically-valid, checksum-failing IBAN must be rejected.
        assert!(iban_valid("GB82 WEST 1234 5698 7654 32"));
        assert!(!iban_valid("GB82 WEST 1234 5698 7654 33"));
        assert!(!iban_valid("DE89 3704 0044 0532 0130 0A")); // letter at end
        assert!(!iban_valid("XX12 345")); // too short
    }

    #[test]
    fn rule_packs_find_email_iban_dob() {
        let packs = RulePacks::new().expect("packs");
        // Both the spaced (standard print) and contiguous IBAN forms.
        let text = "Mail ada@example.invalid, IBAN GB82 WEST 1234 5698 7654 32, born 1990-12-31, alt GB82WEST12345698765432.";
        let d = packs.detect(text);
        let kinds: Vec<EntityKind> = d.iter().map(|x| x.kind).collect();
        assert!(kinds.contains(&EntityKind::Email));
        assert!(kinds.contains(&EntityKind::Iban));
        assert!(kinds.contains(&EntityKind::Dob));
        let ibans: Vec<&str> = d
            .iter()
            .filter(|x| x.kind == EntityKind::Iban)
            .map(|x| &text[x.start..x.end])
            .collect();
        assert!(
            ibans.iter().any(|s| s.contains("WEST")),
            "spaced form missed: {ibans:?}"
        );
        assert!(
            ibans.contains(&"GB82WEST12345698765432"),
            "contiguous form missed: {ibans:?}"
        );
    }

    #[test]
    fn dob_wins_over_phone_on_identical_span() {
        let packs = RulePacks::new().expect("packs");
        let text = "born 1990-12-31 close";
        let resolved = resolve_with_manual_priority(packs.detect(text));
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].kind, EntityKind::Dob);
    }

    #[test]
    fn structured_identifiers_keep_their_types_and_validate_checksums() {
        let packs = RulePacks::new().expect("packs");
        let text = "SIREN 732829320, SIRET 73282932000074, US SSN 078-05-1120, invalid 123456789";
        let found = packs.detect(text);
        assert!(found
            .iter()
            .any(|d| d.kind == EntityKind::Siren && &text[d.start..d.end] == "732829320"));
        assert!(found
            .iter()
            .any(|d| d.kind == EntityKind::Siret && &text[d.start..d.end] == "73282932000074"));
        assert!(found
            .iter()
            .any(|d| d.kind == EntityKind::UsSsn && &text[d.start..d.end] == "078-05-1120"));
        assert!(!found
            .iter()
            .any(|d| d.kind == EntityKind::Siren && &text[d.start..d.end] == "123456789"));
        assert!(!found
            .iter()
            .any(|d| d.kind == EntityKind::UsSsn && &text[d.start..d.end] == "000-12-1234"));
    }

    #[test]
    fn dates_need_birth_context_and_numeric_noise_is_not_phone() {
        let packs = RulePacks::new().expect("packs");
        let text = "born 1990-12-31; date de naissance 31/12/1990; hearing 2024-02-29; port 8080 amount 1234567890 timestamp 2024-02-29T12:30";
        let found = packs.detect(text);
        let dates: Vec<&str> = found
            .iter()
            .filter(|d| d.kind == EntityKind::Dob)
            .map(|d| &text[d.start..d.end])
            .collect();
        assert_eq!(dates, vec!["1990-12-31", "31/12/1990"]);
        assert!(!found.iter().any(|d| d.kind == EntityKind::Phone));
    }

    #[test]
    fn phone_requires_format_and_phone_context() {
        let packs = RulePacks::new().expect("packs");
        let text = "Tel: 01 23 45 67 89; case 01 23 45 67 89; raw 0123456789";
        let found = packs.detect(text);
        let phones: Vec<&str> = found
            .iter()
            .filter(|d| d.kind == EntityKind::Phone)
            .map(|d| &text[d.start..d.end])
            .collect();
        assert_eq!(phones, vec!["01 23 45 67 89"]);
    }

    #[test]
    fn manual_shadows_overlapping_auto() {
        let auto = Detection {
            kind: EntityKind::Phone,
            start: 0,
            end: 10,
            score: 0.6,
            recognizer: Recognizer::RulePack("phone".into()),
        };
        let manual = Detection {
            kind: EntityKind::Person,
            start: 3,
            end: 7,
            score: 1.0,
            recognizer: Recognizer::Manual,
        };
        let resolved = resolve_with_manual_priority(vec![auto, manual]);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].recognizer, Recognizer::Manual);
    }

    #[test]
    fn ensemble_unions_rules_and_neural() {
        use crate::gliner::{GlinerDetector, GlinerSpan, SpanSource};

        struct FixedSource;
        impl SpanSource for FixedSource {
            fn name(&self) -> &str {
                "fixed"
            }

            fn spans(&self, _t: &str, _l: &[&str], _th: f32) -> Result<Vec<GlinerSpan>> {
                Ok(vec![GlinerSpan {
                    label: "person".into(),
                    start: 30,
                    end: 42,
                    score: 0.9,
                }])
            }
        }
        let ens = EnsembleDetector::new(Box::new(GlinerDetector::new(Box::new(FixedSource), 0.5)))
            .expect("ensemble");
        let text = "Mail ada@example.invalid from Marie Dupont";
        let resolved = resolve_with_manual_priority(ens.detect(text));
        let kinds: Vec<EntityKind> = resolved.iter().map(|x| x.kind).collect();
        assert!(
            kinds.contains(&EntityKind::Email),
            "rules layer lost: {kinds:?}"
        );
        assert!(
            kinds.contains(&EntityKind::Person),
            "neural layer lost: {kinds:?}"
        );
        let person = resolved
            .iter()
            .find(|x| x.kind == EntityKind::Person)
            .expect("person");
        assert_eq!(&text[person.start..person.end], "Marie Dupont");
    }

    #[test]
    fn rule_beats_neural_on_identical_span() {
        use crate::gliner::{GlinerDetector, GlinerSpan, SpanSource};

        struct DateAsPerson;
        impl SpanSource for DateAsPerson {
            fn name(&self) -> &str {
                "date-as-person"
            }

            fn spans(&self, _t: &str, _l: &[&str], _th: f32) -> Result<Vec<GlinerSpan>> {
                // the neural pass mislabels the ISO date as a person span
                Ok(vec![GlinerSpan {
                    label: "person".into(),
                    start: 8,
                    end: 18,
                    score: 0.99,
                }])
            }
        }
        let ens = EnsembleDetector::new(Box::new(GlinerDetector::new(Box::new(DateAsPerson), 0.5)))
            .expect("ensemble");
        let text = "Born on 1990-12-31 ok";
        let resolved = resolve_with_manual_priority(ens.detect(text));
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].kind, EntityKind::Dob);
        assert!(matches!(resolved[0].recognizer, Recognizer::RulePack(_)));
    }
}
