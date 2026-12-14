//! Integration tests for persistent, matter-scoped placeholders at the
//! gateway assembly seam (R24 / HCV2-06): tokens survive a restart, matters
//! cannot share a namespace, and refusals are audited without values.

use haven_common::config::HavenConfig;
use haven_common::error::HavenError;
use haven_common::session::{matter_tag, SessionNS};
use haven_gateway::assemble;
use haven_gateway::state::Shared;

fn config(root: &std::path::Path, matter: Option<&str>) -> HavenConfig {
    let mut s = format!(
        "[server]\nbind = \"127.0.0.1\"\nrest_port = 8090\nproxy_port = 8787\ntoken = \"test-token\"\n\n\
         [workspace]\nroot = \"{}\"\n\n\
         [policy]\nagent_restore = \"full\"\nui_restore = \"full\"\n",
        root.display()
    );
    if let Some(id) = matter {
        s.push_str(&format!("\n[matter]\nid = \"{id}\"\n"));
    }
    toml::from_str(&s).expect("config parses")
}

fn fixture(root: &std::path::Path) {
    std::fs::write(
        root.join("case.md"),
        "Contact Ada Example at ada@example.invalid about the matter.",
    )
    .expect("fixture");
}

fn scan_once(state: &Shared) -> String {
    let recs = state.pipeline.ingest_dir(None).expect("ingest");
    assert_eq!(recs.len(), 1);
    state
        .pipeline
        .store
        .clean_text(&recs[0].doc_id)
        .expect("clean")
}

fn first_token(clean: &str) -> String {
    let start = clean.find("<hvn:").expect("scoped token present");
    let rest = &clean[start..];
    let end = rest.find('>').expect("token close") + 1;
    rest[..end].to_string()
}

#[test]
fn same_entity_keeps_its_token_across_gateway_restart() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    fixture(tmp.path());

    let (first, _) = assemble(config(tmp.path(), Some("matter-a"))).expect("assemble first");
    let clean1 = scan_once(&first);
    let token1 = first_token(&clean1);
    assert!(SessionNS::is_token(&token1));
    assert!(token1.contains(&matter_tag("matter-a")));

    // A fresh assembly reads the persisted namespace from the vault.
    let (second, _) = assemble(config(tmp.path(), Some("matter-a"))).expect("assemble second");
    let clean2 = scan_once(&second);
    let token2 = first_token(&clean2);
    assert_eq!(token1, token2, "token must survive restart");
}

#[test]
fn different_matters_cannot_reuse_a_namespace() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    fixture(tmp.path());

    let (a, _) = assemble(config(tmp.path(), Some("matter-a"))).expect("assemble a");
    let token_a = first_token(&scan_once(&a));
    let (b, _) = assemble(config(tmp.path(), Some("matter-b"))).expect("assemble b");
    let token_b = first_token(&scan_once(&b));

    assert_ne!(token_a, token_b, "same original in two matters must differ");
    assert!(token_a.contains(&matter_tag("matter-a")));
    assert!(token_b.contains(&matter_tag("matter-b")));
}

#[test]
fn altered_token_refusal_is_audited_without_the_value() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    fixture(tmp.path());
    let (state, _) = assemble(config(tmp.path(), Some("matter-a"))).expect("assemble");
    let clean = scan_once(&state);
    let token = first_token(&clean);

    let recs = state.pipeline.ingest_dir(None).expect("second ingest");
    let doc_id = &recs[0].doc_id;
    let restored = state
        .pipeline
        .restore("ui", doc_id, None, std::slice::from_ref(&token))
        .expect("valid token restores");
    assert_eq!(restored.len(), 1);

    let altered = token.replace("_0>", "_9>");
    let err = state
        .pipeline
        .restore("ui", doc_id, None, std::slice::from_ref(&altered))
        .expect_err("altered token must refuse");
    match err {
        HavenError::RestoreRefused { unknown } => assert_eq!(unknown, vec![altered.clone()]),
        other => panic!("wrong error: {other:?}"),
    }

    let audit = haven_pipeline::orchestrator::lock(&state.pipeline.audit)
        .records()
        .expect("audit records");
    let refusal = audit
        .iter()
        .find(|r| r.action == "restore_refused")
        .expect("refusal audited");
    let payload = serde_json::to_string(&refusal.payload).expect("payload");
    assert!(
        !payload.contains(&altered),
        "audit must not contain the refused token"
    );
    assert!(refusal.payload["count"].as_u64().expect("count") >= 1);
}
