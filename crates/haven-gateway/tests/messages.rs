//! Integration tests for the Anthropic Messages streaming path (HCV2-07,
//! issue #8): a local provider stub captures exactly what would leave the
//! machine. Seeded canary values must never appear in the captured
//! request body, headers, URI or gateway error responses, while model
//! IDs, tool IDs, thinking signatures, cache controls and protocol
//! headers survive unchanged and the upstream SSE stream is relayed
//! incrementally to its terminal event.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use serde_json::Value;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

use haven_common::config::HavenConfig;
use haven_gateway::{assemble, proxy};

const EMAIL_CANARY: &str = "ada@example.invalid";
const IBAN_CANARY: &str = "GB82 WEST 1234 5698 7654 32";
const IMAGE_B64_MARKER: &str = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=";

const STREAM_REQUEST: &str = include_str!("fixtures/messages/stream-request.json");
const STREAM_RESPONSE_SSE: &str = include_str!("fixtures/messages/stream-response.sse");
const MESSAGE_RESPONSE: &str = include_str!("fixtures/messages/message-response.json");
const COUNT_TOKENS_REQUEST: &str = include_str!("fixtures/messages/count-tokens-request.json");
const UPSTREAM_ERROR: &str = include_str!("fixtures/messages/upstream-error.json");

#[derive(Clone, Debug)]
struct CapturedRequest {
    uri: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Clone)]
struct Stub {
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    gated_stream: bool,
}

fn gated_sse_body() -> Body {
    let split = STREAM_RESPONSE_SSE
        .find("\n\n")
        .map(|i| i + 2)
        .expect("fixture has an event boundary");
    let (first, rest) = STREAM_RESPONSE_SSE.split_at(split);
    let first = first.to_owned();
    let rest = rest.to_owned();
    let stream = futures_util::stream::unfold(0u8, move |stage: u8| {
        let first = first.clone();
        let rest = rest.clone();
        async move {
            match stage {
                0 => Some((Ok::<_, std::io::Error>(first.into_bytes()), 1)),
                1 => {
                    tokio::time::sleep(Duration::from_millis(2500)).await;
                    Some((Ok(rest.into_bytes()), 2))
                }
                _ => None,
            }
        }
    });
    Body::from_stream(stream)
}

async fn capture_messages_request(State(stub): State<Stub>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX)
        .await
        .expect("provider request body");
    let uri = parts.uri.to_string();
    stub.captured
        .lock()
        .expect("capture lock")
        .push(CapturedRequest {
            uri: uri.clone(),
            headers: parts.headers,
            body: body.to_vec(),
        });

    let text = String::from_utf8_lossy(&body);
    if uri.contains("count_tokens") {
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .header("request-id", "req_synthetic_count")
            .body(Body::from(r#"{"input_tokens":1234}"#))
            .expect("stub count response");
    }
    if text.contains("synthetic-rate-limit") {
        return Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .header("content-type", "application/json")
            .header("request-id", "req_synthetic_rate")
            .body(Body::from(UPSTREAM_ERROR))
            .expect("stub error response");
    }
    if text.contains("\"stream\":true") {
        let body = if stub.gated_stream {
            gated_sse_body()
        } else {
            Body::from(STREAM_RESPONSE_SSE)
        };
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .header("request-id", "req_synthetic_stream")
            .body(body)
            .expect("stub SSE response");
    }
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json")
        .header("request-id", "req_synthetic_message")
        .body(Body::from(MESSAGE_RESPONSE))
        .expect("stub JSON response")
}

async fn provider(
    gated_stream: bool,
) -> (
    String,
    Arc<Mutex<Vec<CapturedRequest>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("provider bind");
    let address = listener.local_addr().expect("provider address");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/v1/messages", post(capture_messages_request))
        .route("/v1/messages/count_tokens", post(capture_messages_request))
        .with_state(Stub {
            captured: captured.clone(),
            gated_stream,
        });
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("provider server");
    });
    (format!("http://{address}/v1"), captured, task)
}

fn gateway_config(upstream: &str, root: &std::path::Path) -> HavenConfig {
    toml::from_str(&format!(
        "[server]\nbind = \"127.0.0.1\"\nrest_port = 8090\nproxy_port = 8787\n\
         [workspace]\nroot = \"{}\"\n\
         [upstream]\nanthropic_base_url = \"{}\"\n",
        root.display(),
        upstream
    ))
    .expect("gateway config")
}

async fn gateway(upstream: &str, root: &std::path::Path) -> Router {
    let (state, _) = assemble(gateway_config(upstream, root)).expect("gateway assembly");
    proxy::router(state)
}

async fn spawn_gateway(
    upstream: &str,
    root: &std::path::Path,
) -> (String, tokio::task::JoinHandle<()>) {
    let (state, _) = assemble(gateway_config(upstream, root)).expect("gateway assembly");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("gateway bind");
    let address = listener.local_addr().expect("gateway address");
    let task = tokio::spawn(async move {
        axum::serve(listener, proxy::router(state))
            .await
            .expect("gateway server");
    });
    (format!("http://{address}"), task)
}

fn messages_request(
    path: &str,
    body: &[u8],
    credentials: bool,
    content_type: &str,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", content_type)
        .header("accept", "text/event-stream")
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "synthetic-beta-1")
        .header("x-stainless-retry-count", "0");
    if credentials {
        builder = builder
            .header("x-api-key", "synthetic-anthropic-key")
            .header("authorization", "Bearer synthetic-provider-token");
    }
    builder
        .body(Body::from(body.to_vec()))
        .expect("gateway request")
}

async fn post_messages(app: &Router, path: &str, body: &[u8], credentials: bool) -> Response {
    app.clone()
        .oneshot(messages_request(
            path,
            body,
            credentials,
            "application/json",
        ))
        .await
        .expect("gateway response")
}

async fn body_bytes(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response bytes")
        .to_vec()
}

fn event_types(sse: &str) -> Vec<String> {
    sse.split("\n\n")
        .filter_map(|event| event.lines().find_map(|line| line.strip_prefix("event: ")))
        .map(str::to_owned)
        .collect()
}

fn text_deltas(sse: &str) -> Vec<String> {
    sse.split("\n\n")
        .filter_map(|event| {
            let data = event.lines().find_map(|line| line.strip_prefix("data: "))?;
            let value: Value = serde_json::from_str(data).ok()?;
            value["delta"]["text"].as_str().map(str::to_owned)
        })
        .collect()
}

fn assert_no_canary(haystack: &str, surface: &str) {
    assert!(
        !haystack.contains(EMAIL_CANARY),
        "email canary leaked into {surface}"
    );
    assert!(
        !haystack.contains(IBAN_CANARY),
        "IBAN canary leaked into {surface}"
    );
    assert!(
        !haystack.contains(IMAGE_B64_MARKER),
        "image payload leaked into {surface}"
    );
}

#[tokio::test]
async fn messages_stream_preserves_envelope_and_relays_sse_verbatim() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider(false).await;
    let gateway = gateway(&upstream, temp.path()).await;

    let response = post_messages(&gateway, "/v1/messages", STREAM_REQUEST.as_bytes(), true).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .expect("streaming content type"),
        "text/event-stream"
    );
    assert_eq!(
        response.headers().get("request-id").expect("request id"),
        "req_synthetic_stream"
    );

    let relayed = body_bytes(response).await;
    assert_eq!(
        relayed,
        STREAM_RESPONSE_SSE.as_bytes(),
        "SSE must be relayed byte-for-byte, placeholders unrestored"
    );
    let relayed_text = String::from_utf8(relayed).expect("SSE UTF-8");
    assert_eq!(
        event_types(&relayed_text),
        [
            "message_start",
            "ping",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );
    let deltas = text_deltas(&relayed_text);
    assert_eq!(deltas[0], "Contact <Emai", "token split opens the delta");
    assert!(
        deltas
            .concat()
            .contains("<Email_0> with the synthetic confirmation."),
        "split token must reassemble at the client: {:?}",
        deltas.concat()
    );

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(requests.len(), 1);
    let sent = &requests[0];
    assert_eq!(sent.uri, "/v1/messages");
    assert_eq!(sent.headers["x-api-key"], "synthetic-anthropic-key");
    assert_eq!(
        sent.headers["authorization"],
        "Bearer synthetic-provider-token"
    );
    assert_eq!(sent.headers["anthropic-version"], "2023-06-01");
    assert_eq!(sent.headers["anthropic-beta"], "synthetic-beta-1");
    assert_eq!(sent.headers["x-stainless-retry-count"], "0");
    assert_no_canary(&format!("{:?}", sent.headers), "upstream request headers");
    assert_no_canary(&sent.uri, "upstream request URI");

    let sent_text = String::from_utf8(sent.body.clone()).expect("upstream body UTF-8");
    assert_no_canary(&sent_text, "upstream request body");
    let sent_json: Value = serde_json::from_slice(&sent.body).expect("upstream body JSON");
    assert_eq!(sent_json["model"], "claude-sonnet-synthetic");
    assert_eq!(sent_json["stream"], true);
    assert_eq!(sent_json["max_tokens"], 1024);
    let system_text = sent_json["system"][0]["text"]
        .as_str()
        .expect("system text");
    assert!(system_text.contains("<Email_0>"), "system email tokenized");
    assert!(system_text.contains("<Iban_0>"), "system IBAN tokenized");
    assert_eq!(
        sent_json["system"][0]["cache_control"]["type"], "ephemeral",
        "cache control preserved"
    );
    let tool_result = &sent_json["messages"][0]["content"][1];
    assert_eq!(tool_result["tool_use_id"], "toolu_synthetic_1");
    let result_text = tool_result["content"][0]["text"]
        .as_str()
        .expect("tool result text");
    assert!(
        result_text.contains("<Iban_0>"),
        "tool result IBAN tokenized"
    );
    assert!(
        result_text.contains("<Email_0>"),
        "tool result email tokenized"
    );
    let assistant = &sent_json["messages"][1]["content"];
    assert_eq!(
        assistant[0]["signature"], "synthetic-signature-do-not-alter",
        "thinking signature preserved"
    );
    assert_eq!(assistant[1]["id"], "toolu_synthetic_1");
    assert_eq!(assistant[1]["name"], "lookup_filing");
    assert_eq!(assistant[1]["input"]["query"], "filing for <Email_0>");
    assert_eq!(assistant[1]["input"]["account"], "<Iban_0>");
    assert_eq!(assistant[1]["input"]["limit"], 3);
    assert_eq!(
        sent_json["messages"][2]["content"],
        "Please continue with the synthetic summary."
    );
    assert_eq!(sent_json["tools"][0]["name"], "lookup_filing");
    assert_eq!(sent_json["metadata"]["user_id"], "synthetic-user-42");

    server.abort();
}

#[tokio::test]
async fn messages_non_stream_json_relayed_unrestored() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider(false).await;
    let gateway = gateway(&upstream, temp.path()).await;

    let request = format!(
        r#"{{"model":"claude-sonnet-synthetic","max_tokens":16,"messages":[{{"role":"user","content":"Mail {EMAIL_CANARY} about {IBAN_CANARY}"}}]}}"#
    );
    let response = post_messages(&gateway, "/v1/messages", request.as_bytes(), true).await;
    assert_eq!(response.status(), StatusCode::OK);
    let relayed = body_bytes(response).await;
    let relayed_text = String::from_utf8(relayed.clone()).expect("JSON UTF-8");
    assert_no_canary(&relayed_text, "non-stream response");
    let expected: Value = serde_json::from_str(MESSAGE_RESPONSE).expect("fixture JSON");
    let actual: Value = serde_json::from_slice(&relayed).expect("relayed JSON");
    assert_eq!(actual, expected, "placeholders stay in agent space");

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(requests.len(), 1);
    assert_no_canary(
        &String::from_utf8_lossy(&requests[0].body),
        "upstream request body",
    );
    server.abort();
}

#[tokio::test]
async fn messages_count_tokens_tokenizes_and_relays_count() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider(false).await;
    let gateway = gateway(&upstream, temp.path()).await;

    let response = post_messages(
        &gateway,
        "/v1/messages/count_tokens",
        COUNT_TOKENS_REQUEST.as_bytes(),
        true,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get("request-id").expect("request id"),
        "req_synthetic_count"
    );
    let relayed: Value =
        serde_json::from_slice(&body_bytes(response).await).expect("count response JSON");
    assert_eq!(relayed, serde_json::json!({ "input_tokens": 1234 }));

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].uri, "/v1/messages/count_tokens");
    let sent_text = String::from_utf8_lossy(&requests[0].body);
    assert_no_canary(&sent_text, "count_tokens upstream body");
    let sent_json: Value = serde_json::from_slice(&requests[0].body).expect("upstream JSON");
    assert_eq!(sent_json["model"], "claude-sonnet-synthetic");
    assert!(
        sent_json["system"]
            .as_str()
            .expect("system string")
            .contains("<Email_0>"),
        "system string tokenized for count_tokens"
    );
    assert_eq!(
        sent_json["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    server.abort();
}

#[tokio::test]
async fn messages_missing_provider_credentials_refused_before_upstream() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider(false).await;
    let gateway = gateway(&upstream, temp.path()).await;
    let body = br#"{"model":"claude-sonnet-synthetic","max_tokens":8,"messages":[{"role":"user","content":"synthetic ping"}]}"#;

    // No credentials at all.
    let response = post_messages(&gateway, "/v1/messages", body, false).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let text = String::from_utf8(body_bytes(response).await).expect("error UTF-8");
    assert!(text.contains("require provider credentials"), "{text}");
    assert_eq!(captured.lock().expect("capture lock").len(), 0);

    // Whitespace-only credential counts as missing.
    let blank = gateway
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages/count_tokens")
                .header("content-type", "application/json")
                .header("x-api-key", "   ")
                .body(Body::from(body.to_vec()))
                .expect("blank credential request"),
        )
        .await
        .expect("gateway response");
    assert_eq!(blank.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(captured.lock().expect("capture lock").len(), 0);

    // An authorization-only caller (OAuth-style) is admitted.
    let authorized = gateway
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages")
                .header("content-type", "application/json")
                .header("authorization", "Bearer synthetic-provider-token")
                .body(Body::from(body.to_vec()))
                .expect("authorized request"),
        )
        .await
        .expect("gateway response");
    assert_eq!(authorized.status(), StatusCode::OK);
    assert_eq!(captured.lock().expect("capture lock").len(), 1);

    server.abort();
}

#[tokio::test]
async fn messages_malformed_and_unknown_shapes_fail_closed_value_free() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider(false).await;
    let gateway = gateway(&upstream, temp.path()).await;

    let cases: Vec<(&str, Vec<u8>, StatusCode)> = vec![
        (
            "unknown content block carrying a canary",
            br#"{"model":"claude-sonnet-synthetic","max_tokens":8,"messages":[{"role":"user","content":[{"type":"future_block","text":"ada@example.invalid"}]}]}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "image block",
            format!(
                r#"{{"model":"claude-sonnet-synthetic","max_tokens":8,"messages":[{{"role":"user","content":[{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{IMAGE_B64_MARKER}"}}}}]}}]}}"#
            )
            .into_bytes(),
            StatusCode::FORBIDDEN,
        ),
        (
            "document block",
            br#"{"model":"claude-sonnet-synthetic","max_tokens":8,"messages":[{"role":"user","content":[{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"QUJD"}}]}]}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "truncated JSON with a canary",
            br#"{"model":"claude-sonnet-synthetic","messages":[{"role":"user","content":"ada@example.invalid"}"#.to_vec(),
            StatusCode::BAD_REQUEST,
        ),
        (
            "missing model",
            br#"{"max_tokens":8,"messages":[{"role":"user","content":"synthetic"}]}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "blank model",
            br#"{"model":"  ","messages":[{"role":"user","content":"synthetic"}]}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "empty messages",
            br#"{"model":"claude-sonnet-synthetic","messages":[]}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "missing messages",
            br#"{"model":"claude-sonnet-synthetic"}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "top-level array",
            br#"[1,2,3]"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "message without role",
            br#"{"model":"claude-sonnet-synthetic","messages":[{"content":"synthetic"}]}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "tool_use without input",
            br#"{"model":"claude-sonnet-synthetic","messages":[{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"lookup_filing"}]}]}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
        (
            "unknown system block",
            br#"{"model":"claude-sonnet-synthetic","system":[{"type":"image"}],"messages":[{"role":"user","content":"synthetic"}]}"#.to_vec(),
            StatusCode::FORBIDDEN,
        ),
    ];

    for (name, body, expected) in cases {
        let response = post_messages(&gateway, "/v1/messages", &body, true).await;
        assert_eq!(response.status(), expected, "case: {name}");
        let text = String::from_utf8(body_bytes(response).await).expect("error UTF-8");
        assert_no_canary(&text, &format!("refusal for {name}"));
        assert_eq!(
            captured.lock().expect("capture lock").len(),
            0,
            "case {name} must never reach the provider"
        );
    }

    // Non-JSON content type refuses before parsing.
    let response = gateway
        .clone()
        .oneshot(messages_request(
            "/v1/messages",
            br#"{"model":"claude-sonnet-synthetic","messages":[{"role":"user","content":"synthetic"}]}"#,
            true,
            "text/plain",
        ))
        .await
        .expect("gateway response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(captured.lock().expect("capture lock").len(), 0);

    server.abort();
}

#[tokio::test]
async fn messages_tripwire_refuses_canary_in_fields_the_walker_preserves() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider(false).await;
    let gateway = gateway(&upstream, temp.path()).await;

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "canary in opaque metadata",
            format!(
                r#"{{"model":"claude-sonnet-synthetic","max_tokens":8,"metadata":{{"note":"{EMAIL_CANARY}"}},"messages":[{{"role":"user","content":"synthetic ping"}}]}}"#
            )
            .into_bytes(),
        ),
        (
            "canary in preserved thinking text",
            format!(
                r#"{{"model":"claude-sonnet-synthetic","max_tokens":8,"messages":[{{"role":"assistant","content":[{{"type":"thinking","thinking":"contact {EMAIL_CANARY}","signature":"synthetic-signature"}}]}},{{"role":"user","content":"synthetic ping"}}]}}"#
            )
            .into_bytes(),
        ),
        (
            "canary in a tool name the walker preserves",
            format!(
                r#"{{"model":"claude-sonnet-synthetic","max_tokens":8,"messages":[{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_1","name":"lookup_{EMAIL_CANARY}","input":{{"query":"synthetic"}}}}]}}]}}"#
            )
            .into_bytes(),
        ),
    ];

    for (name, body) in cases {
        let response = post_messages(&gateway, "/v1/messages", &body, true).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "case: {name}");
        let text = String::from_utf8(body_bytes(response).await).expect("error UTF-8");
        assert!(
            text.contains("sensitive text remains"),
            "case {name}: tripwire rule label expected, got {text}"
        );
        assert_no_canary(&text, &format!("tripwire refusal for {name}"));
        assert_eq!(
            captured.lock().expect("capture lock").len(),
            0,
            "case {name} must never reach the provider"
        );
    }

    server.abort();
}

#[tokio::test]
async fn messages_upstream_error_status_body_and_request_id_relayed() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider(false).await;
    let gateway = gateway(&upstream, temp.path()).await;

    let body = br#"{"model":"claude-sonnet-synthetic","max_tokens":8,"messages":[{"role":"user","content":"synthetic-rate-limit scenario"}]}"#;
    let response = post_messages(&gateway, "/v1/messages", body, true).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        response.headers().get("request-id").expect("request id"),
        "req_synthetic_rate"
    );
    let relayed: Value = serde_json::from_slice(&body_bytes(response).await).expect("error JSON");
    let expected: Value = serde_json::from_str(UPSTREAM_ERROR).expect("fixture JSON");
    assert_eq!(relayed, expected);
    assert_eq!(captured.lock().expect("capture lock").len(), 1);

    server.abort();
}

#[tokio::test]
async fn messages_streaming_reaches_client_incrementally() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, _captured, server) = provider(true).await;
    let (gateway_url, gateway_task) = spawn_gateway(&upstream, temp.path()).await;

    let client = reqwest::Client::new();
    let mut response = client
        .post(format!("{gateway_url}/v1/messages"))
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("x-api-key", "synthetic-anthropic-key")
        .header("anthropic-version", "2023-06-01")
        .body(STREAM_REQUEST)
        .send()
        .await
        .expect("gateway response");
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    // The stub holds its second chunk for 2.5s. An incremental relay
    // delivers the first chunk well before that; a buffering relay would
    // only deliver anything once the whole body is complete.
    let first = tokio::time::timeout(Duration::from_secs(2), response.chunk())
        .await
        .expect("first chunk must arrive before the stub finishes")
        .expect("first chunk read")
        .expect("first chunk present");
    assert!(
        STREAM_RESPONSE_SSE.as_bytes().starts_with(&first),
        "first chunk is a prefix of the SSE stream"
    );

    let mut collected = first.to_vec();
    while let Some(chunk) = response.chunk().await.expect("chunk read") {
        collected.extend_from_slice(&chunk);
    }
    assert_eq!(collected, STREAM_RESPONSE_SSE.as_bytes());
    let text = String::from_utf8(collected).expect("SSE UTF-8");
    assert_eq!(
        event_types(&text).last().map(String::as_str),
        Some("message_stop"),
        "stream ends at the terminal event"
    );

    gateway_task.abort();
    server.abort();
}
