use std::sync::{Arc, Mutex};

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

#[derive(Clone, Debug)]
struct CapturedRequest {
    uri: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

async fn capture_responses_request(
    State(captured): State<Arc<Mutex<Vec<CapturedRequest>>>>,
    request: Request<Body>,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX)
        .await
        .expect("provider request body");
    captured
        .lock()
        .expect("capture lock")
        .push(CapturedRequest {
            uri: parts.uri.to_string(),
            headers: parts.headers,
            body: body.to_vec(),
        });

    let turn = captured.lock().expect("capture lock").len();
    let events = match turn {
        1 => concat!(
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_tool\",\"status\":\"in_progress\"}}\n\n",
            "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"item_call\",\"type\":\"function_call\",\"call_id\":\"call_lookup\",\"name\":\"lookup_record\",\"arguments\":\"\"}}\n\n",
            "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"item_call\",\"delta\":\"{\\\"query\\\":\\\"<Email_0>\\\"}\"}\n\n",
            "event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"item_call\",\"arguments\":\"{\\\"query\\\":\\\"<Email_0>\\\"}\"}\n\n",
            "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"item_call\",\"type\":\"function_call\",\"call_id\":\"call_lookup\",\"name\":\"lookup_record\",\"arguments\":\"{\\\"query\\\":\\\"<Email_0>\\\"}\"}}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_tool\",\"status\":\"completed\",\"output\":[{\"id\":\"item_call\",\"type\":\"function_call\",\"call_id\":\"call_lookup\",\"name\":\"lookup_record\",\"arguments\":\"{\\\"query\\\":\\\"<Email_0>\\\"}\"}]}}\n\n",
        ),
        2 => concat!(
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_tool_result\",\"status\":\"in_progress\"}}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"item_text\",\"delta\":\"Synthetic result received.\"}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_tool_result\",\"status\":\"completed\",\"output\":[{\"id\":\"item_text\",\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Synthetic result received.\"}]}]}}\n\n",
        ),
        _ => concat!(
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_follow_up\",\"status\":\"in_progress\"}}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"item_final\",\"delta\":\"Follow-up complete.\"}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_follow_up\",\"status\":\"completed\",\"output\":[{\"id\":\"item_final\",\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Follow-up complete.\"}]}]}}\n\n",
        ),
    };

    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .body(Body::from(events))
        .expect("stub SSE response")
}

async fn provider() -> (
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
        .route("/v1/responses", post(capture_responses_request))
        .with_state(captured.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("provider server");
    });
    (format!("http://{address}/v1"), captured, task)
}

async fn gateway(upstream: &str, root: &std::path::Path) -> Router {
    let config: HavenConfig = toml::from_str(&format!(
        "[server]\nbind = \"127.0.0.1\"\nrest_port = 8090\nproxy_port = 8787\n\
         [workspace]\nroot = \"{}\"\n\
         [upstream]\nopenai_base_url = \"{}\"\n",
        root.display(),
        upstream
    ))
    .expect("gateway config");
    let (state, _) = assemble(config).expect("gateway assembly");
    proxy::router(state)
}

async fn responses_request(app: &Router, body: &[u8]) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .header("authorization", "Bearer synthetic-test-token")
                .header("openai-beta", "responses=experimental")
                .header("x-stainless-retry-count", "0")
                .body(Body::from(body.to_vec()))
                .expect("gateway request"),
        )
        .await
        .expect("gateway response")
}

async fn sse_body(response: Response) -> Vec<u8> {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("SSE bytes");
    bytes.to_vec()
}

fn event_types(bytes: &[u8]) -> Vec<String> {
    String::from_utf8(bytes.to_vec())
        .expect("SSE UTF-8")
        .split("\n\n")
        .filter_map(|event| event.lines().find_map(|line| line.strip_prefix("event: ")))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn responses_streams_tool_round_trip_and_follow_up_turn() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider().await;
    let gateway = gateway(&upstream, temp.path()).await;

    let first = br#"{"model":"gpt-test","stream":true,"input":[{"role":"user","content":"synthetic request for ada@example.invalid"}],"tools":[{"type":"function","name":"lookup_record","parameters":{"type":"object"}}],"reasoning":{"effort":"low","opaque":"encrypted-reasoning-placeholder"},"metadata":{"opaque_extension":{"future_field":[1,"keep-me"]}}}"#;
    let first_response = responses_request(&gateway, first).await;
    assert_eq!(first_response.status(), StatusCode::OK);
    assert_eq!(
        first_response
            .headers()
            .get("content-type")
            .expect("streaming content type"),
        "text/event-stream"
    );
    let first_events = sse_body(first_response).await;
    assert_eq!(
        event_types(&first_events),
        [
            "response.created",
            "response.output_item.added",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.done",
            "response.output_item.done",
            "response.completed",
        ]
    );
    let first_events_text = String::from_utf8(first_events).expect("first SSE UTF-8");
    assert!(first_events_text.contains("resp_tool"));
    assert!(first_events_text.contains("item_call"));
    assert!(first_events_text.contains("call_lookup"));
    assert!(first_events_text.contains("<Email_0>"));

    let tool_result = br#"{"model":"gpt-test","stream":true,"previous_response_id":"resp_tool","input":[{"type":"function_call","id":"item_call","call_id":"call_lookup","name":"lookup_record","arguments":"{\"query\":\"<Email_0>\"}"},{"type":"function_call_output","call_id":"call_lookup","output":"synthetic tool result for ada@example.invalid"}],"metadata":{"opaque_extension":{"future_field":[1,"keep-me"]}}}"#;
    let tool_response = responses_request(&gateway, tool_result).await;
    assert_eq!(
        event_types(&sse_body(tool_response).await)
            .last()
            .map(String::as_str),
        Some("response.completed")
    );

    let follow_up = br#"{"model":"gpt-test","stream":true,"previous_response_id":"resp_tool_result","input":[{"role":"user","content":"synthetic follow-up for ada@example.invalid"}],"metadata":{"opaque_extension":{"future_field":[1,"keep-me"]}}}"#;
    let follow_up_response = responses_request(&gateway, follow_up).await;
    assert_eq!(
        event_types(&sse_body(follow_up_response).await),
        [
            "response.created",
            "response.output_text.delta",
            "response.completed"
        ]
    );

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].uri, "/v1/responses");
    let first_egress: Value =
        serde_json::from_slice(&requests[0].body).expect("first request JSON");
    let second: Value = serde_json::from_slice(&requests[1].body).expect("tool request JSON");
    let third: Value = serde_json::from_slice(&requests[2].body).expect("follow-up request JSON");
    assert_eq!(first_egress["model"], "gpt-test");
    assert_eq!(first_egress["input"][0]["role"], "user");
    assert!(first_egress["input"][0]["content"]
        .as_str()
        .expect("first input content")
        .contains("<Email_0>"));
    assert_eq!(
        first_egress["reasoning"]["opaque"],
        "encrypted-reasoning-placeholder"
    );
    assert_eq!(
        first_egress["metadata"]["opaque_extension"]["future_field"][1],
        "keep-me"
    );
    assert_eq!(second["previous_response_id"], "resp_tool");
    assert_eq!(second["input"][0]["id"], "item_call");
    assert_eq!(second["input"][0]["call_id"], "call_lookup");
    assert_eq!(second["input"][1]["call_id"], "call_lookup");
    assert!(second["input"][1]["output"]
        .as_str()
        .expect("function result output")
        .contains("<Email_0>"));
    assert_eq!(third["previous_response_id"], "resp_tool_result");
    assert!(third["input"][0]["content"]
        .as_str()
        .expect("follow-up content")
        .contains("<Email_0>"));
    // Zero seeded canary bytes leave the machine on any turn.
    assert!(requests.iter().all(|request| !request
        .body
        .windows(b"ada@example.invalid".len())
        .any(|window| window == b"ada@example.invalid")));
    for request in &requests {
        assert_eq!(
            request.headers["authorization"],
            "Bearer synthetic-test-token"
        );
        assert_eq!(request.headers["openai-beta"], "responses=experimental");
        assert_eq!(request.headers["x-stainless-retry-count"], "0");
    }

    server.abort();
}

#[tokio::test]
async fn responses_unknown_continuation_fails_closed() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider().await;
    let gateway = gateway(&upstream, temp.path()).await;

    // Establish a warm tracker with a real streamed turn.
    let first_response = responses_request(
        &gateway,
        br#"{"model":"gpt-test","stream":true,"input":[{"role":"user","content":"hello"}]}"#,
    )
    .await;
    assert_eq!(first_response.status(), StatusCode::OK);
    let _ = sse_body(first_response).await;

    // A forged continuation token must be refused before any egress.
    let forged = responses_request(
        &gateway,
        br#"{"model":"gpt-test","stream":true,"previous_response_id":"resp_forged","input":[{"role":"user","content":"continue forged"}]}"#,
    )
    .await;
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);
    assert_eq!(captured.lock().expect("capture lock").len(), 1);

    server.abort();
}

#[tokio::test]
async fn responses_unknown_tool_output_and_items_fail_closed() {
    let temp = TempDir::new().expect("temp dir");
    let (upstream, captured, server) = provider().await;
    let gateway = gateway(&upstream, temp.path()).await;

    // Output for a call that was never issued: no egress.
    let orphan = responses_request(
        &gateway,
        br#"{"model":"gpt-test","input":[{"type":"function_call_output","call_id":"call_never_issued","output":"orphan result"}]}"#,
    )
    .await;
    assert_eq!(orphan.status(), StatusCode::FORBIDDEN);
    assert!(captured.lock().expect("capture lock").is_empty());

    // Unknown input item types are refused until classified (wire contract).
    let unknown = responses_request(
        &gateway,
        br#"{"model":"gpt-test","input":[{"type":"unknown_future_item","payload":"safe"}]}"#,
    )
    .await;
    assert_eq!(unknown.status(), StatusCode::FORBIDDEN);
    assert!(captured.lock().expect("capture lock").is_empty());

    // Sensitive text hiding in an opaque field trips the final tripwire.
    let smuggled = responses_request(
        &gateway,
        br#"{"model":"gpt-test","input":[{"role":"user","content":"hello"}],"metadata":{"note":"ada@example.invalid"}}"#,
    )
    .await;
    assert_eq!(smuggled.status(), StatusCode::FORBIDDEN);
    assert!(captured.lock().expect("capture lock").is_empty());

    server.abort();
}
