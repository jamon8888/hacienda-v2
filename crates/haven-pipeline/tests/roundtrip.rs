//! Property test: tokenize -> restore must be the identity for arbitrary
//! filler text (PRD chapter 14). The strategy excludes '<'/'>' filler, the
//! documented M1 limitation of naive placeholder replacement.

use proptest::prelude::*;

use haven_common::model::{Detection, EntityKind, Recognizer};
use haven_common::session::SessionNS;
use haven_pipeline::{resolve_with_manual_priority, restore, tokenize};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn tokenize_restore_roundtrip(
        name in "[A-Z][a-z]{1,10} [A-Z][a-z]{1,10}",
        before in "[^<>]{0,120}",
        after in "[^<>]{0,120}",
    ) {
        let text = format!("{before}{name}{after}");
        if let Some(pos) = text.find(&name) {
            let det = Detection {
                kind: EntityKind::Person,
                start: pos,
                end: pos + name.len(),
                score: 0.95,
                recognizer: Recognizer::RulePack("prop".into()),
            };
            let resolved = resolve_with_manual_priority(vec![det]);
            let mut ns = SessionNS::new();
            let doc = tokenize(&text, &resolved, "prop", &mut ns, 0);
            prop_assert_eq!(1, doc.entries.len());
            prop_assert_eq!(text, restore(&doc.clean_text, &doc.entries));
        }
    }

    #[test]
    fn repeated_original_gets_one_placeholder(
        name in "[A-Z][a-z]{1,8}",
        count in 1usize..4,
    ) {
        // The session namespace guarantees consistency: every occurrence of
        // the same original mints the same placeholder (PRD 5.3).
        let text = vec![name.as_str(); count].join(" and ");
        let mut dets = Vec::new();
        let mut from = 0usize;
        while let Some(pos) = text[from..].find(&name) {
            let start = from + pos;
            dets.push(Detection {
                kind: EntityKind::Person,
                start,
                end: start + name.len(),
                score: 0.95,
                recognizer: Recognizer::RulePack("prop".into()),
            });
            from = start + name.len();
        }
        let resolved = resolve_with_manual_priority(dets);
        let mut ns = SessionNS::new();
        let doc = tokenize(&text, &resolved, "prop", &mut ns, 0);
        let labels: Vec<&str> = doc
            .entries
            .iter()
            .map(|e| e.placeholder.as_str())
            .collect();
        prop_assert!(labels.windows(2).all(|w| w[0] == w[1]));
        prop_assert_eq!(text, restore(&doc.clean_text, &doc.entries));
    }
}
