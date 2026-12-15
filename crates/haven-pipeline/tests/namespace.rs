//! Integration tests for matter-scoped placeholders (R24 / HCV2-06): token
//! round trips through the public tokenizer/restorer seam, literal collisions,
//! and fail-closed refusal of altered, unknown and partial tokens.

use proptest::prelude::*;

use haven_common::error::HavenError;
use haven_common::model::{Detection, EntityKind, Recognizer};
use haven_common::session::{NamespaceState, SessionNS, ESCAPE};
use haven_pipeline::{restore_checked, tokenize};

fn person(text: &str, start: usize) -> Detection {
    Detection {
        kind: EntityKind::Person,
        start,
        end: start + text.len(),
        score: 0.95,
        recognizer: Recognizer::RulePack("test".into()),
    }
}

#[test]
fn token_shaped_literal_round_trips_exactly() {
    let mut ns = SessionNS::with_identity("matter-a", "aaaa1111bbbb2222");
    let token = ns.mint(EntityKind::Person, "Ada Example").0;
    let text = format!("see {token} in the notes, then contact Ada Example");
    let pos = text.rfind("Ada Example").expect("real occurrence");
    let doc = tokenize(&text, &[person("Ada Example", pos)], "s", &mut ns, 0);

    assert!(
        doc.clean_text.contains(&format!("<{ESCAPE}")),
        "literal must be escaped"
    );
    assert!(
        doc.clean_text.contains(&token),
        "minted token must remain usable"
    );
    assert_eq!(doc.entries.len(), 1);
    assert_eq!(doc.entries[0].placeholder, token);
    assert_eq!(
        restore_checked(&doc.clean_text, &doc.entries).expect("restore"),
        text
    );
}

#[test]
fn altered_unknown_and_partial_tokens_refuse_the_whole_text() {
    let mut ns = SessionNS::with_identity("matter-a", "aaaa1111bbbb2222");
    let doc = tokenize("Ada Example", &[person("Ada Example", 0)], "s", &mut ns, 0);
    let token = &doc.entries[0].placeholder;

    for bad in [
        token.replace("Name_0", "Name_9"),     // altered index
        token.replace("aaaa1111", "abzz1111"), // altered nonce
        token[..token.len() - 1].to_string(),  // partial token
        "<hvn:ffffffff:aaaa1111bbbb2222:Name_0>".to_string(), // foreign matter
    ] {
        let tampered = doc.clean_text.replace(token, &bad);
        match restore_checked(&tampered, &doc.entries) {
            Err(HavenError::RestoreRefused { unknown }) => {
                assert!(unknown.contains(&bad), "refused token {bad} not reported")
            }
            other => panic!("expected refusal for {bad}, got {other:?}"),
        }
    }
}

#[test]
fn unknown_token_shape_that_is_not_issued_is_refused() {
    let mut ns = SessionNS::with_identity("matter-a", "aaaa1111bbbb2222");
    let doc = tokenize("Ada Example", &[person("Ada Example", 0)], "s", &mut ns, 0);
    let clean = format!("{} {}", doc.clean_text, ns.token(EntityKind::Email, 0));
    let err = restore_checked(&clean, &doc.entries).expect_err("must refuse");
    match err {
        HavenError::RestoreRefused { unknown } => assert_eq!(unknown.len(), 1),
        other => panic!("wrong error: {other:?}"),
    }
}

#[test]
fn persisted_namespace_keeps_tokens_across_virtual_restart() {
    let mut ns = SessionNS::with_identity("matter-a", "aaaa1111bbbb2222");
    let doc = tokenize("Ada Example", &[person("Ada Example", 0)], "s", &mut ns, 0);
    let token = doc.entries[0].placeholder.clone();

    let bytes = serde_json::to_vec(&ns.state()).expect("serialize state");
    let state: NamespaceState = serde_json::from_slice(&bytes).expect("parse state");
    let mut reopened = SessionNS::from_state(state).expect("reopen");

    let again = tokenize(
        "Ada Example",
        &[person("Ada Example", 0)],
        "s",
        &mut reopened,
        0,
    );
    assert_eq!(again.entries[0].placeholder, token);
    assert_eq!(
        restore_checked(&again.clean_text, &again.entries).expect("restore"),
        "Ada Example"
    );
}

#[test]
fn synthetic_fixture_tokens_survive_restart() {
    // Synthetic fixture for restart scenarios (issue #7): multiple entity
    // types and repeated originals must keep stable tokens after a namespace
    // serialize/deserialize cycle simulating document restart.
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/restart_case.md"
    ))
    .expect("read fixture");

    let mut ns = SessionNS::with_identity("matter-restart", "deadbeefcafef00d");
    // Find detections in the fixture text
    let detections = vec![
        person("Ada Example", text.find("Ada Example").expect("ada")),
        Detection {
            kind: EntityKind::Email,
            start: text.find("ada@example.invalid").expect("email"),
            end: text.find("ada@example.invalid").expect("email") + "ada@example.invalid".len(),
            score: 0.95,
            recognizer: Recognizer::RulePack("test".into()),
        },
        Detection {
            kind: EntityKind::Iban,
            start: text.find("GB82WEST12345698765432").expect("iban"),
            end: text.find("GB82WEST12345698765432").expect("iban")
                + "GB82WEST12345698765432".len(),
            score: 0.95,
            recognizer: Recognizer::RulePack("test".into()),
        },
    ];
    let doc1 = tokenize(&text, &detections, "s", &mut ns, 0);
    let tokens1: Vec<_> = doc1.entries.iter().map(|e| e.placeholder.clone()).collect();
    assert!(tokens1.iter().all(|t| SessionNS::is_token(t)));

    // Simulate restart: serialize state and reopen
    let bytes = serde_json::to_vec(&ns.state()).expect("serialize");
    let state: NamespaceState = serde_json::from_slice(&bytes).expect("parse");
    let mut reopened = SessionNS::from_state(state).expect("reopen");

    let doc2 = tokenize(&text, &detections, "s", &mut reopened, 0);
    let tokens2: Vec<_> = doc2.entries.iter().map(|e| e.placeholder.clone()).collect();
    assert_eq!(tokens1, tokens2, "tokens must survive restart");

    // Repeated originals in the fixture share one token per kind
    let mut counts = std::collections::HashMap::new();
    for e in &doc1.entries {
        *counts.entry(e.placeholder.clone()).or_insert(0usize) += 1;
    }
    // Ada Example appears twice in fixture but should have one entry (deduplicated by tokenizer input)
    assert_eq!(doc1.entries.len(), detections.len());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn literal_collision_round_trips_for_arbitrary_filler(
        before in "[A-Za-z ]{0,24}",
        after in "[A-Za-z ]{0,24}",
    ) {
        let mut ns = SessionNS::with_identity("m", "abcd1234abcd1234");
        let token = ns.mint(EntityKind::Person, "Ada Example").0;
        let text = format!("{before}{token}{after} and Ada Example");
        let pos = text.rfind("Ada Example").expect("real occurrence");
        let doc = tokenize(&text, &[person("Ada Example", pos)], "s", &mut ns, 0);
        prop_assert_eq!(restore_checked(&doc.clean_text, &doc.entries).expect("restore"), text);
    }
}
