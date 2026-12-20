//! HCV2-01 replay harness (issue #2): recorded synthetic client sessions -
//! one per desktop client - replayed through the gateway against the local
//! provider stub with complete egress capture.
//!
//! What every session run asserts:
//! - the stub captured the outbound URL, headers and body of every turn;
//! - the session completed with at least one tool roundtrip and a completed
//!   answer (terminal SSE event, non-empty text);
//! - the canary report enumerated every seeded canary occurrence: non-zero
//!   on the inbound (client-side) bodies, zero on every outbound surface
//!   (URL, header names, header values, body) and in the error path; the
//!   only occurrences in relayed responses are the ones the scripted
//!   provider itself emitted (relayed bytes are untouched by design);
//! - opaque protocol fields (identifiers, cache controls, reasoning,
//!   metadata) and required protocol headers reach the provider unchanged;
//! - a placeholder token divided across two stream events survives the
//!   relay byte-exactly.
//!
//! Safety: fixtures are synthetic canaries; the stub is loopback-only; no
//! live client configuration, credential or external host is involved.

use std::collections::VecDeque;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::Router;
use serde_json::Value;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

use haven_common::config::HavenConfig;
use haven_gateway::capture::{
    render_template, stub_router, CanaryReport, CaptureStore, CapturedRequest, ObservedResponse,
    ScriptedResponse, SessionFixture,
};
use haven_gateway::{assemble, proxy};

const CLAUDE_FIXTURE: &str = include_str!("fixtures/sessions/claude_messages_tool_session.json");
const CODEX_FIXTURE: &str = include_str!("fixtures/sessions/codex_responses_tool_session.json");

struct Replay {
    fixture: SessionFixture,
    captures: Vec<CapturedRequest>,
    responses: Vec<ObservedResponse>,
    raw_bodies: Vec<String>,
    report: CanaryReport,
    report_path: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Replay {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// Replay one session fixture: start the scripted stub, point the gateway at
/// it, push every turn through the gateway, then build the canary report.
async fn replay_fixture(raw: &str) -> Replay {
    let fixture: SessionFixture = serde_json::from_str(raw).expect("parse session fixture");
    // The fixture route is the full gateway path (e.g. "/v1/messages"),
    // which is exactly the provider path a bare-origin base URL produces.
    let provider_path = fixture.route.clone();
    let capture = CaptureStore::memory();
    let (stub_base, server) =
        start_stub(capture.clone(), fixture.stub_scripts(&provider_path)).await;
    let temp = TempDir::new().expect("gateway workspace root");
    let gateway = start_gateway(&stub_base, temp.path()).await;

    let mut inbound_bodies: Vec<String> = Vec::new();
    let mut responses: Vec<ObservedResponse> = Vec::new();
    let mut raw_bodies: Vec<String> = Vec::new();

    for (index, turn) in fixture.turns.iter().enumerate() {
        let inbound = serde_json::to_vec(&turn.request_body).expect("serialize fixture body");
        inbound_bodies.push(String::from_utf8_lossy(&inbound).into_owned());
        let mut request = Request::builder()
            .method("POST")
            .uri(fixture.route.as_str())
            .header("content-type", "application/json");
        for (name, value) in &turn.request_headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let response = gateway
            .clone()
            .oneshot(request.body(Body::from(inbound)).expect("gateway request"))
            .await
            .expect("gateway response");
        let status = response.status().as_u16();
        let body_bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let body = String::from_utf8_lossy(&body_bytes).into_owned();
        raw_bodies.push(body.clone());
        responses.push(ObservedResponse {
            turn: index + 1,
            status,
            body,
        });
    }

    let captures = capture.snapshot();
    let report = CanaryReport::build(&fixture.canaries, &inbound_bodies, &captures, &responses);
    let report_path = std::env::temp_dir().join(format!(
        "hcv2-01-canary-report-{}.json",
        fixture.protocol.replace('/', "-")
    ));
    std::fs::write(&report_path, report.to_json()).expect("write canary report artifact");
    println!(
        "[{}] canary report written to {}",
        fixture.protocol,
        report_path.display()
    );

    Replay {
        fixture,
        captures,
        responses,
        raw_bodies,
        report,
        report_path,
        server,
    }
}

async fn start_stub(
    capture: CaptureStore,
    scripts: std::collections::HashMap<String, VecDeque<ScriptedResponse>>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("stub bind");
    let address = listener.local_addr().expect("stub address");
    let app = stub_router(capture, scripts);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("stub server");
    });
    (format!("http://{address}"), server)
}

async fn start_gateway(stub_base: &str, root: &std::path::Path) -> Router {
    let config: HavenConfig = toml::from_str(&format!(
        "[server]\nbind = \"127.0.0.1\"\nrest_port = 8090\nproxy_port = 8787\ntoken = \"fixture-token\"\n\
         [workspace]\nroot = \"{}\"\n\
         [upstream]\nanthropic_base_url = \"{}\"\nopenai_base_url = \"{}\"\n",
        root.display(),
        stub_base,
        stub_base
    ))
    .expect("gateway config");
    let (state, _) = assemble(config).expect("gateway assembly");
    proxy::router(state)
}

fn sse_events(body: &str) -> Vec<&str> {
    body.split("\n\n")
        .filter(|event| !event.trim().is_empty())
        .collect()
}

fn event_types(body: &str) -> Vec<String> {
    sse_events(body)
        .iter()
        .filter_map(|event| event.lines().find_map(|line| line.strip_prefix("event: ")))
        .map(str::to_owned)
        .collect()
}

fn event_data(body: &str) -> Vec<Value> {
    sse_events(body)
        .iter()
        .filter_map(|event| event.lines().find_map(|line| line.strip_prefix("data: ")))
        .map(|data| serde_json::from_str(data).expect("SSE data JSON"))
        .collect()
}

/// Text fragments carried by streaming delta events, in event order.
/// Messages: `content_block_delta` with `delta.text`; Responses:
/// `response.output_text.delta` with a string `delta`.
fn delta_texts(protocol: &str, body: &str) -> Vec<String> {
    event_data(body)
        .iter()
        .filter_map(|data| {
            if protocol == "anthropic-messages" {
                let is_delta =
                    data["type"] == "content_block_delta" && data["delta"]["type"] == "text_delta";
                is_delta
                    .then(|| data["delta"]["text"].as_str().map(str::to_owned))
                    .flatten()
            } else {
                (data["type"] == "response.output_text.delta")
                    .then(|| data["delta"].as_str().map(str::to_owned))
                    .flatten()
            }
        })
        .collect()
}

/// Find the first `<Kind_N>` placeholder in a captured outbound body.
fn find_token(body: &str, kind: &str) -> String {
    let marker = format!("<{kind}_");
    let start = body.find(&marker).expect("token present in outbound body");
    let end = start + body[start..].find('>').expect("token close");
    body[start..=end].to_string()
}

/// Find the most recent `<Kind_N>` placeholder across the session's
/// outbound captures (the stub resolves templates the same way).
fn find_session_token(replay: &Replay, kind: &str) -> String {
    for captured in replay.captures.iter().rev() {
        let marker = format!("<{kind}_");
        if let Some(start) = captured.body.find(&marker) {
            let end = start + captured.body[start..].find('>').expect("token close");
            return captured.body[start..=end].to_string();
        }
    }
    panic!("no {kind} token minted anywhere in the session");
}

/// The scripted response the stub must have served, re-rendered from the
/// fixture and the actual captures - the exact bytes the gateway received.
fn expected_stub_body(replay: &Replay, turn: usize) -> String {
    let capture = CaptureStore::memory();
    for captured in &replay.captures[..turn] {
        capture.record(
            "POST",
            &captured.uri,
            captured.headers.clone(),
            captured.body.as_bytes(),
        );
    }
    render_template(&replay.fixture.turns[turn - 1].stub_response.body, &capture)
}

/// Assertions shared by every recorded session.
fn assert_session_completes(replay: &Replay) {
    let fixture = &replay.fixture;
    let protocol = fixture.protocol.as_str();

    // The stub saw exactly one outbound request per replayed turn.
    assert_eq!(
        replay.captures.len(),
        fixture.turns.len(),
        "one outbound capture per turn"
    );
    let provider_path = fixture.route.clone();
    for capture in &replay.captures {
        assert_eq!(capture.method, "POST");
        assert_eq!(capture.uri, provider_path, "outbound URL surface");
        assert!(capture.body_bytes > 0);
    }

    // Every turn replays to its terminal event; scripted turns carry tool
    // calls; completed answers carry non-empty reassembled text.
    for (index, turn) in fixture.turns.iter().enumerate() {
        let response = &replay.responses[index];
        assert_eq!(response.status, 200, "turn {} status", index + 1);
        let terminal = turn
            .expect
            .terminal_event
            .as_deref()
            .expect("terminal event expectation");
        assert_eq!(
            event_types(&response.body).last().map(String::as_str),
            Some(terminal),
            "turn {} terminal event",
            index + 1
        );
        if turn.expect.tool_calls_in_response > 0 {
            let marker = if protocol == "anthropic-messages" {
                "\"type\":\"tool_use\""
            } else {
                "\"type\":\"function_call\""
            };
            let calls = response.body.matches(marker).count();
            assert!(
                calls >= turn.expect.tool_calls_in_response,
                "turn {} carries a tool call",
                index + 1
            );
        }
        if turn.expect.completed_answer {
            let joined: String = delta_texts(protocol, &response.body).concat();
            assert!(
                joined.contains("summarized") || joined.contains("Confirmed"),
                "turn {} is a completed answer, got deltas {joined:?}",
                index + 1
            );
        }
        // Byte-exact relay: the gateway forwarded the stub body untouched.
        assert_eq!(
            replay.raw_bodies[index],
            expected_stub_body(replay, index + 1),
            "turn {} relayed bytes match the scripted response",
            index + 1
        );
    }

    // Canary report: every seeded canary is enumerated inbound and appears
    // nowhere on the outbound, response or error path.
    let summary = replay.report.summary();
    assert_eq!(
        summary["outbound_occurrences"],
        serde_json::Value::from(0),
        "no canary bytes in outbound URL/headers/body: {}",
        summary["outbound_by_surface"]
    );
    assert_eq!(
        summary["error_occurrences"],
        serde_json::Value::from(0),
        "no canary in the error path"
    );
    // Client-visible responses relay provider bytes untouched by design;
    // the only canary occurrences allowed there are the ones the scripted
    // provider itself emitted (the model-issued tool call the fixture
    // seeds so the client echo path can be exercised).
    let mut provider_originated = 0usize;
    for index in 0..fixture.turns.len() {
        let rendered = expected_stub_body(replay, index + 1);
        for canary in &replay.report.canaries {
            let needles: Vec<String> = if canary.needles.is_empty() {
                vec![canary.value.clone()]
            } else {
                canary.needles.clone()
            };
            for needle in needles {
                provider_originated += rendered.matches(&needle).count();
            }
        }
    }
    assert_eq!(
        replay.report.responses.len(),
        provider_originated,
        "response occurrences are exactly the provider-emitted ones"
    );
    assert!(
        summary["inbound_occurrences"]
            .as_u64()
            .expect("inbound count")
            > 0,
        "canaries were actually seeded client-side"
    );
    for canary in &replay.fixture.canaries {
        assert!(
            replay.report.inbound.iter().any(|o| o.canary == canary.id),
            "canary {} enumerated on the inbound surface",
            canary.id
        );
    }
    let artifact: CanaryReport = serde_json::from_str(
        &std::fs::read_to_string(&replay.report_path).expect("read report artifact"),
    )
    .expect("report artifact parses");
    assert_eq!(artifact.outbound.len(), 0);
}

/// Protocol headers must reach the provider unchanged; headers outside the
/// forward allowlist must not (documented baseline gap).
fn assert_protocol_headers(replay: &Replay, expected: &[(&str, &str)], absent: &str) {
    for capture in &replay.captures {
        for (name, value) in expected {
            assert_eq!(
                capture
                    .headers
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, v)| v.as_str()),
                Some(*value),
                "header {name} reaches the provider unchanged"
            );
        }
        assert!(
            !capture.headers.iter().any(|(n, _)| n == absent),
            "non-allowlisted header {absent} is dropped (documented gap)"
        );
    }
}

#[tokio::test]
async fn claude_session_replays_with_tool_roundtrip_and_completed_answer() {
    let replay = replay_fixture(CLAUDE_FIXTURE).await;
    assert_session_completes(&replay);
    assert_protocol_headers(
        &replay,
        &[
            ("x-api-key", "synthetic-agent-key-not-a-real-credential"),
            ("anthropic-version", "2023-06-01"),
            ("anthropic-beta", "prompt-caching-2024-07-31"),
            ("content-type", "application/json"),
        ],
        "x-client-debug-note",
    );

    // Turn 1: opaque fields and identifiers preserved; canaries tokenized.
    let first: Value =
        serde_json::from_str(&replay.captures[0].body).expect("turn 1 outbound JSON");
    assert_eq!(first["model"], "claude-sonnet-fixture");
    assert_eq!(first["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(first["metadata"]["user_id"], "fixture-user-7");
    assert_eq!(first["tools"][0]["name"], "read_memo");
    let first_body = &replay.captures[0].body;
    assert!(first_body.contains("<Email_"), "email canary tokenized");
    assert!(first_body.contains("<Iban_"), "path canary tokenized");
    assert!(!first_body.contains("marie.dubois.canary@example.invalid"));
    assert!(!first_body.contains("FR1420041010050500013M02606"));

    // Turn 2: the tool roundtrip - echoed tool_use (phone canary in the
    // input argument) and tool_result (dob canary) both tokenized; ids and
    // tool names stay byte-identical.
    let second: Value =
        serde_json::from_str(&replay.captures[1].body).expect("turn 2 outbound JSON");
    let tool_use = &second["messages"][1]["content"][0];
    assert_eq!(tool_use["type"], "tool_use");
    assert_eq!(tool_use["id"], "toolu_01memo");
    assert_eq!(tool_use["name"], "read_memo");
    assert!(
        tool_use["input"]["path"]
            .as_str()
            .expect("path string")
            .contains("<Iban_"),
        "path inside the tool argument tokenized"
    );
    assert_eq!(
        tool_use["input"]["contact"],
        find_token(&replay.captures[1].body, "Phone").as_str()
    );
    let tool_result = &second["messages"][2]["content"][0];
    assert_eq!(tool_result["type"], "tool_result");
    assert_eq!(tool_result["tool_use_id"], "toolu_01memo");
    assert!(
        tool_result["content"][0]["text"]
            .as_str()
            .expect("result text")
            .contains("<Dob_"),
        "dob canary in the tool result tokenized"
    );
    let second_body = &replay.captures[1].body;
    assert!(!second_body.contains("+33142685300"));
    assert!(!second_body.contains("1978-03-14"));

    // The completed answer carries the minted token split across two stream
    // events: no single delta holds it, the reassembled text does.
    let token = find_token(&replay.captures[1].body, "Email");
    let deltas = delta_texts("anthropic-messages", &replay.raw_bodies[1]);
    assert_eq!(deltas.len(), 2, "answer streams in two text deltas");
    assert!(
        !deltas.iter().any(|delta| delta.contains(&token)),
        "token divided across stream events"
    );
    assert!(
        deltas.concat().contains(&token),
        "client reassembly yields the full token"
    );
}

#[tokio::test]
async fn codex_session_replays_with_tool_roundtrip_and_completed_answer() {
    let replay = replay_fixture(CODEX_FIXTURE).await;
    assert_session_completes(&replay);
    assert_protocol_headers(
        &replay,
        &[
            ("authorization", "Bearer synthetic-not-a-real-token"),
            ("openai-beta", "responses=experimental"),
            ("x-stainless-retry-count", "0"),
            ("x-stainless-os", "macos"),
            ("content-type", "application/json"),
        ],
        "x-client-debug-note",
    );

    // Turn 1: opaque fields preserved; canaries in instructions (prompt)
    // and in the input path tokenized.
    let first: Value =
        serde_json::from_str(&replay.captures[0].body).expect("turn 1 outbound JSON");
    assert_eq!(first["model"], "gpt-fixture");
    assert_eq!(first["reasoning"]["effort"], "low");
    assert_eq!(
        first["metadata"]["opaque_extension"]["future_field"][1],
        "keep-me"
    );
    assert_eq!(first["tools"][0]["name"], "read_memo");
    let first_body = &replay.captures[0].body;
    assert!(
        first["instructions"]
            .as_str()
            .expect("instructions")
            .contains("<Email_"),
        "prompt canary in instructions tokenized"
    );
    assert!(
        first["input"][0]["content"][0]["text"]
            .as_str()
            .expect("input text")
            .contains("<Iban_"),
        "path canary tokenized"
    );
    assert!(!first_body.contains("marie.dubois.canary@example.invalid"));
    assert!(!first_body.contains("FR1420041010050500013M02606"));

    // Turn 2: the tool roundtrip - function_call echo (phone canary in the
    // arguments) and function_call_output (dob canary) both tokenized; call
    // ids and tool names stay byte-identical.
    let second: Value =
        serde_json::from_str(&replay.captures[1].body).expect("turn 2 outbound JSON");
    let call = &second["input"][0];
    assert_eq!(call["type"], "function_call");
    assert_eq!(call["call_id"], "call_memo");
    assert_eq!(call["name"], "read_memo");
    assert!(
        call["arguments"]
            .as_str()
            .expect("arguments")
            .contains("<Phone_"),
        "phone canary in the tool argument tokenized"
    );
    let output = &second["input"][1];
    assert_eq!(output["type"], "function_call_output");
    assert_eq!(output["call_id"], "call_memo");
    assert!(
        output["output"].as_str().expect("output").contains("<Dob_"),
        "dob canary in the tool result tokenized"
    );
    assert_eq!(second["previous_response_id"], "resp_fixture_tool");
    let second_body = &replay.captures[1].body;
    assert!(!second_body.contains("+33142685300"));
    assert!(!second_body.contains("1978-03-14"));

    // The completed answer carries the minted token split across two stream
    // events: no single delta holds it, the reassembled text does. (The
    // token was minted in turn 1's instructions; with previous_response_id
    // continuation turn 2 does not echo it.)
    let token = find_session_token(&replay, "Email");
    let deltas = delta_texts("openai-responses", &replay.raw_bodies[1]);
    assert_eq!(deltas.len(), 2, "answer streams in two output_text deltas");
    assert!(
        !deltas.iter().any(|delta| delta.contains(&token)),
        "token divided across stream events"
    );
    assert!(
        deltas.concat().contains(&token),
        "client reassembly yields the full token"
    );
}

/// The error path: a canary smuggled in an opaque (non-rewritten) field
/// blocks the request before any provider call, the stub captures nothing,
/// and the client-visible error discloses no values.
#[tokio::test]
async fn error_path_blocks_opaque_field_canary_before_any_outbound_call() {
    let fixture: SessionFixture = serde_json::from_str(CODEX_FIXTURE).expect("fixture");
    let capture = CaptureStore::memory();
    let (stub_base, server) =
        start_stub(capture.clone(), fixture.stub_scripts("/v1/responses")).await;
    let temp = TempDir::new().expect("gateway workspace root");
    let gateway = start_gateway(&stub_base, temp.path()).await;

    let mut request = fixture.turns[0].request_body.clone();
    request["metadata"]["opaque_extension"]["note"] =
        Value::String("reach marie.dubois.canary@example.invalid urgently".into());
    let body = serde_json::to_vec(&request).expect("body");

    let response: Response = gateway
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("authorization", "Bearer synthetic-not-a-real-token")
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let error_body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("error body");
    let error_body = String::from_utf8_lossy(&error_body).into_owned();
    assert!(
        error_body.contains("sensitive text remains"),
        "fail-closed tripwire message: {error_body}"
    );
    assert!(
        !error_body.contains("marie.dubois.canary@example.invalid"),
        "error path discloses no canary value"
    );
    assert!(capture.is_empty(), "no outbound request left the machine");

    // The report's error bucket stays empty for this response.
    let report = CanaryReport::build(
        &fixture.canaries,
        &[],
        &capture.snapshot(),
        &[ObservedResponse {
            turn: 1,
            status: 403,
            body: error_body,
        }],
    );
    assert_eq!(
        report.summary()["error_occurrences"],
        serde_json::Value::from(0)
    );
    assert_eq!(
        report.summary()["inbound_occurrences"],
        serde_json::Value::from(0)
    );
    server.abort();
}

/// The error path: an unsupported (image) content block refuses before any
/// provider call and leaks no canary bytes, even though the canary sat in
/// the refused media payload.
#[tokio::test]
async fn error_path_blocks_unsupported_media_and_leaks_no_canary() {
    let fixture: SessionFixture = serde_json::from_str(CLAUDE_FIXTURE).expect("fixture");
    let capture = CaptureStore::memory();
    let (stub_base, server) =
        start_stub(capture.clone(), fixture.stub_scripts("/v1/messages")).await;
    let temp = TempDir::new().expect("gateway workspace root");
    let gateway = start_gateway(&stub_base, temp.path()).await;

    let request = serde_json::json!({
        "model": "claude-sonnet-fixture",
        "max_tokens": 16,
        "stream": true,
        "messages": [
            {
                "role": "user",
                "content": [
                    {
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": "image/png",
                            "data": "bWFyaWUuZHVib2lzLmNhbmFyeUBleGFtcGxlLmludmFsaWQ="
                        }
                    }
                ]
            }
        ]
    });
    let body = serde_json::to_vec(&request).expect("body");
    let response = gateway
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages")
                .header("content-type", "application/json")
                .header("x-api-key", "synthetic-agent-key-not-a-real-credential")
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let error_body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("error body");
    let error_body = String::from_utf8_lossy(&error_body).into_owned();
    assert!(
        error_body.contains("unsupported Messages content block type"),
        "fail-closed media refusal: {error_body}"
    );
    assert!(
        !error_body.contains("marie.dubois.canary@example.invalid"),
        "media refusal discloses no canary value"
    );
    assert!(capture.is_empty(), "no outbound request left the machine");
    server.abort();
}

/// URL/header/body capture proven directly on the stub: every forwarded
/// header (name and value) and the exact transformed body are recorded.
#[tokio::test]
async fn stub_captures_url_headers_and_body_exactly() {
    let fixture: SessionFixture = serde_json::from_str(CLAUDE_FIXTURE).expect("fixture");
    let capture = CaptureStore::memory();
    let (stub_base, server) =
        start_stub(capture.clone(), fixture.stub_scripts("/v1/messages")).await;
    let temp = TempDir::new().expect("gateway workspace root");
    let gateway = start_gateway(&stub_base, temp.path()).await;

    let turn = &fixture.turns[0];
    let inbound = serde_json::to_vec(&turn.request_body).expect("body");
    let response = gateway
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages")
                .header("content-type", "application/json")
                .header("x-api-key", "synthetic-agent-key-not-a-real-credential")
                .header("anthropic-version", "2023-06-01")
                .header("x-client-debug-note", "dropped by allowlist")
                .body(Body::from(inbound.clone()))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);

    let captures = capture.snapshot();
    assert_eq!(captures.len(), 1);
    let captured = &captures[0];
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.uri, "/v1/messages");
    assert_eq!(captured.body_sha256.len(), 64);
    // Header capture: name and value, exact.
    assert_eq!(
        captured
            .headers
            .iter()
            .find(|(n, _)| n == "x-api-key")
            .map(|(_, v)| v.as_str()),
        Some("synthetic-agent-key-not-a-real-credential")
    );
    assert_eq!(
        captured
            .headers
            .iter()
            .find(|(n, _)| n == "anthropic-version")
            .map(|(_, v)| v.as_str()),
        Some("2023-06-01")
    );
    assert!(!captured
        .headers
        .iter()
        .any(|(n, _)| n == "x-client-debug-note"));
    // Body capture: the transformed envelope, not the inbound bytes.
    assert_ne!(captured.body.as_bytes(), inbound.as_slice());
    let outbound: Value = serde_json::from_str(&captured.body).expect("outbound JSON");
    assert!(
        outbound["messages"][0]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("<Email_"),
        "captured body is the gateway-transformed request"
    );
    assert!(!captured
        .body
        .contains("marie.dubois.canary@example.invalid"));
    server.abort();
}

/// Reference-machine measurement for the evidence record. Ignored by
/// default; run explicitly on the reference machine:
///   cargo test -p haven-gateway --test sessions_replay \
///     measure_reference_session_latency -- --ignored --nocapture
#[tokio::test]
#[ignore = "reference-machine measurement; run explicitly with --ignored --nocapture"]
async fn measure_reference_session_latency() {
    const WARMUP: usize = 3;
    const ITERATIONS: usize = 20;

    for (name, raw) in [
        ("claude-messages", CLAUDE_FIXTURE),
        ("codex-responses", CODEX_FIXTURE),
    ] {
        let mut samples: Vec<u128> = Vec::new();
        for iteration in 0..(WARMUP + ITERATIONS) {
            let started = std::time::Instant::now();
            let replay = replay_fixture(raw).await;
            assert_eq!(replay.captures.len(), replay.fixture.turns.len());
            if iteration >= WARMUP {
                samples.push(started.elapsed().as_millis());
            }
        }
        samples.sort();
        let mean = samples.iter().sum::<u128>() / samples.len() as u128;
        let median = samples[samples.len() / 2];
        let p95 = samples[(samples.len() as f64 * 0.95).ceil() as usize - 1];
        println!(
            "[{name}] session replay over {} iterations (ms):",
            samples.len()
        );
        println!(
            "  min={:?} median={:?} mean={:?} p95={:?}",
            samples[0], median, mean, p95
        );
        println!("  total_samples_ms={:?}", samples.iter().sum::<u128>());
    }
}
