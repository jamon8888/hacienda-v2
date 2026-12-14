//! GLiNER neural layer: the anno adapter seam (PRD chapter 5.2).
//!
//! A span source is the neural backend contract: flat NER over an ordered
//! label list, byte offsets back into the text. The real backend is the
//! ONNX int8 GLiNER 2.5 export loaded in-process (M3 adapter, ADR-4);
//! until it lands, `engine = "gliner"` refuses to assemble (fail closed)
//! and this module carries the contract, the label mapping and the fusion
//! point the real backend plugs into.

use tracing::warn;

use haven_common::error::Result;
use haven_common::model::{Detection, EntityKind, Recognizer};

use crate::detector::Detector;

/// Byte-offset span as returned by a neural backend.
#[derive(Debug, Clone, PartialEq)]
pub struct GlinerSpan {
    pub label: String,
    pub start: usize,
    pub end: usize,
    pub score: f32,
}

/// Neural backend contract: GLiNER-style flat NER (text + ordered labels
/// -> scored spans). Implementations must return byte offsets that fall
/// on char boundaries of `text`; the detector re-checks defensively.
pub trait SpanSource: Send + Sync {
    fn name(&self) -> &str;
    fn spans(&self, text: &str, labels: &[&str], threshold: f32) -> Result<Vec<GlinerSpan>>;
}

/// Ordered entity-type labels handed to the model (GLiNER prompt order:
/// soft types first - checksummed formats like IBAN stay the rules layer's
/// job, where the mod-97 check beats any confidence score).
///
/// Labels compete through the shared encoder prompt (adding one can lower
/// another's confidence), so this list stays at the checkpoint's core PII
/// vocabulary (gliner_multi_pii-v1: no "location" - "address" covers it).
pub const DEFAULT_LABELS: &[&str] = &[
    "person",
    "organization",
    "email",
    "phone number",
    "iban",
    "date of birth",
    "address",
];

/// GLiNER label -> HAVEN entity kind. Unknown labels are dropped (they
/// would surface as `Custom` noise); extend here before widening
/// `DEFAULT_LABELS`.
fn label_kind(label: &str) -> Option<EntityKind> {
    match label.trim().to_ascii_lowercase().as_str() {
        "person" | "name" => Some(EntityKind::Person),
        "organization" | "org" | "company" => Some(EntityKind::Org),
        "location" | "address" => Some(EntityKind::Location),
        "email" => Some(EntityKind::Email),
        "phone number" | "phone" => Some(EntityKind::Phone),
        "iban" => Some(EntityKind::Iban),
        "date of birth" | "dob" | "date_of_birth" => Some(EntityKind::Dob),
        "siren" => Some(EntityKind::Siren),
        "siret" => Some(EntityKind::Siret),
        "social security number" | "ssn" => Some(EntityKind::UsSsn),
        _ => None,
    }
}

/// Detector over a neural span source: applies the kind mapping, the
/// confidence floor and span sanity checks. A failing source degrades to
/// "no neural detections" with a warn (the rules layer still covers the
/// document at the ensemble level) - the same degrade-not-fail semantics
/// as the search reader losing its sidecar.
pub struct GlinerDetector {
    source: Box<dyn SpanSource>,
    threshold: f32,
}

impl GlinerDetector {
    pub fn new(source: Box<dyn SpanSource>, threshold: f32) -> Self {
        GlinerDetector { source, threshold }
    }
}

impl Detector for GlinerDetector {
    fn detect(&self, text: &str) -> Vec<Detection> {
        let spans = match self.source.spans(text, DEFAULT_LABELS, self.threshold) {
            Ok(s) => s,
            Err(e) => {
                warn!(
                    source = self.source.name(),
                    error = %e,
                    "neural span source failed; degrading to rules-only for this text"
                );
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for s in spans {
            if s.score < self.threshold {
                continue;
            }
            let Some(kind) = label_kind(&s.label) else {
                continue;
            };
            // Byte offsets must land on char boundaries and stay in range;
            // a bad offset would corrupt the manifest entry, so drop it.
            if s.start >= s.end
                || s.end > text.len()
                || !text.is_char_boundary(s.start)
                || !text.is_char_boundary(s.end)
            {
                continue;
            }
            out.push(Detection {
                kind,
                start: s.start,
                end: s.end,
                score: s.score,
                recognizer: Recognizer::GliNER(s.label.clone()),
            });
        }
        out
    }

    fn name(&self) -> &'static str {
        "gliner"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic fixture backend: returns preset spans regardless of
    /// input (the detector owns threshold, mapping and validation).
    struct FixtureSource {
        spans: Vec<GlinerSpan>,
    }

    impl SpanSource for FixtureSource {
        fn name(&self) -> &str {
            "fixture"
        }

        fn spans(&self, _t: &str, _l: &[&str], _th: f32) -> Result<Vec<GlinerSpan>> {
            Ok(self.spans.clone())
        }
    }

    fn span(label: &str, start: usize, end: usize, score: f32) -> GlinerSpan {
        GlinerSpan {
            label: label.to_string(),
            start,
            end,
            score,
        }
    }

    #[test]
    fn maps_labels_and_applies_threshold() {
        let det = GlinerDetector::new(
            Box::new(FixtureSource {
                spans: vec![
                    span("person", 0, 12, 0.92),
                    span("phone number", 13, 25, 0.81),
                    span("date of birth", 26, 36, 0.75),
                    span("unknown_label", 37, 45, 0.99), // dropped: no kind
                    span("person", 46, 52, 0.30),        // dropped: threshold
                ],
            }),
            0.5,
        );
        let text = "Marie Dupont +33612345678 1990-12-31 xxxxxxxx yyyyyy";
        let d = det.detect(text);
        let kinds: Vec<EntityKind> = d.iter().map(|x| x.kind).collect();
        assert_eq!(kinds, vec![EntityKind::Person, EntityKind::Phone, EntityKind::Dob]);
        assert!(matches!(d[0].recognizer, Recognizer::GliNER(_)));
        assert_eq!(&text[d[0].start..d[0].end], "Marie Dupont");
    }

    #[test]
    fn drops_spans_outside_the_text_or_off_char_boundaries() {
        let det = GlinerDetector::new(
            Box::new(FixtureSource {
                spans: vec![
                    span("person", 0, 10_000, 0.9), // out of range
                    span("person", 8, 4, 0.9),      // end <= start
                ],
            }),
            0.5,
        );
        assert!(det.detect("Marie Dupont").is_empty());

        // byte 8 cuts inside 'é' (2-byte UTF-8 sequence) -> dropped
        let det2 = GlinerDetector::new(
            Box::new(FixtureSource {
                spans: vec![span("person", 0, 8, 0.9)],
            }),
            0.5,
        );
        assert!(det2.detect("Marie Dépôt").is_empty());
    }

    #[test]
    fn failing_source_degrades_to_no_detections() {
        struct Boom;
        impl SpanSource for Boom {
            fn name(&self) -> &str {
                "boom"
            }

            fn spans(&self, _: &str, _: &[&str], _: f32) -> Result<Vec<GlinerSpan>> {
                Err(haven_common::error::HavenError::Config("model exploded".into()))
            }
        }
        let det = GlinerDetector::new(Box::new(Boom), 0.5);
        assert!(det.detect("anything").is_empty());
        assert_eq!(det.name(), "gliner");
    }
}
