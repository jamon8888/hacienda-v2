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
            "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"item_call\",\"delta\":\"{\\\"query\\\":\\\"synthetic query\\\"}\"}\n\n",
            "event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"item_call\",\"arguments\":\"{\\\"query\\\":\\\"synthetic query\\\"}\"}\n\n",
            "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"item_call\",\"type\":\"function_call\",\"call_id\":\"call_lookup\",\"name\":\"lookup_record\",\"arguments\":\"{\\\"query\\\":\\\"synthetic query\\\"}\"}}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_tool\",\"status\":\"completed\",\"output\":[{\"id\":\"item_call\",\"type\":\"function_call\",\"call_id\":\"call_lookup\",\"name\":\"lookup_record\",\"arguments\":\"{\\\"query\\\":\\\"synthetic query\\\"}\"}]}}\n\n",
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

async fn event_types(response: Response) -> Vec<String> {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("SSE bytes");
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

    let first = br#"{"model":"gpt-test","stream":true,"input":[{"role":"user","content":"synthetic request"}],"tools":[{"type":"function","name":"lookup_record","parameters":{"type":"object"}}],"reasoning":{"effort":"low","opaque":"encrypted-reasoning-placeholder"},"metadata":{"opaque_extension":{"future_field":[1,"keep-me"]}}}"#;
    let first_response = responses_request(&gateway, first).await;
    assert_eq!(first_response.status(), StatusCode::OK);
    assert_eq!(
        first_response
            .headers()
            .get("content-type")
            .expect("streaming content type"),
        "text/event-stream"
    );
    assert_eq!(
        event_types(first_response).await,
        [
            "response.created",
            "response.output_item.added",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.done",
            "response.output_item.done",
            "response.completed",
        ]
    );

    let tool_result = br#"{"model":"gpt-test","stream":true,"previous_response_id":"resp_tool","input":[{"type":"function_call","id":"item_call","call_id":"call_lookup","name":"lookup_record","arguments":"{\"query\":\"synthetic query\"}"},{"type":"function_call_output","call_id":"call_lookup","output":"synthetic tool result"}],"metadata":{"opaque_extension":{"future_field":[1,"keep-me"]}}}"#;
    let tool_response = responses_request(&gateway, tool_result).await;
    assert_eq!(
        event_types(tool_response).await.last().map(String::as_str),
        Some("response.completed")
    );

    let follow_up = br#"{"model":"gpt-test","stream":true,"previous_response_id":"resp_tool_result","input":[{"role":"user","content":"synthetic follow-up"}],"metadata":{"opaque_extension":{"future_field":[1,"keep-me"]}}}"#;
    let follow_up_response = responses_request(&gateway, follow_up).await;
    assert_eq!(
        event_types(follow_up_response).await,
        [
            "response.created",
            "response.output_text.delta",
            "response.completed"
        ]
    );

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].uri, "/v1/responses");
    // The gateway re-serializes the transformed envelope (serde_json key
    // order), so equality is semantic: every opaque field and string value
    // must survive unchanged (wire contract: opaque fields preserved
    // byte-semantically, not byte-identically).
    let assert_semantically_equal = |outbound: &[u8], inbound: &[u8], turn: &str| {
        let outbound: Value = serde_json::from_slice(outbound).expect("outbound JSON");
        let inbound: Value = serde_json::from_slice(inbound).expect("inbound JSON");
        assert_eq!(outbound, inbound, "{turn}: transformed envelope diverged");
    };
    assert_semantically_equal(&requests[0].body, first, "first turn");
    assert_semantically_equal(&requests[1].body, tool_result, "tool turn");
    assert_semantically_equal(&requests[2].body, follow_up, "follow-up turn");
    for request in &requests {
        assert_eq!(
            request.headers["authorization"],
            "Bearer synthetic-test-token"
        );
        assert_eq!(request.headers["openai-beta"], "responses=experimental");
        assert_eq!(request.headers["x-stainless-retry-count"], "0");
    }
    let second: Value = serde_json::from_slice(&requests[1].body).expect("tool request JSON");
    assert_eq!(second["input"][0]["call_id"], "call_lookup");
    assert_eq!(second["input"][1]["call_id"], second["input"][0]["call_id"]);
    assert_eq!(
        second["metadata"]["opaque_extension"]["future_field"][1],
        "keep-me"
    );

    server.abort();
}
