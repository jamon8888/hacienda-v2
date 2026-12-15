//! LLM proxy surface (:8787). Two shapes share one pipeline:
//! - the field-aware paths (Anthropic Messages + token counting, Codex
//!   Responses) rewrite only documented content-bearing fields, run the
//!   detector tripwire over the transformed envelope and relay the upstream
//!   body as an unparsed stream, so SSE framing, terminal events and
//!   tool-use arguments reach the agent byte-semantically (HCV2-07/08,
//!   wire contract `docs/specs/hacienda-v2-wire.md`);
//! - Chat Completions keeps the historical generic pass shape: tokenize
//!   every request string, restore every response string.
//!
//! Auth note: this surface forwards the agent's provider credentials and
//! therefore does not require the HAVEN bearer token; the loopback bind is
//! the boundary (PRD chapter 8, trust boundaries).

use std::collections::HashSet;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{Stream, StreamExt};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::info;

use haven_common::error::HavenError;
use haven_common::session::SessionNS;
use haven_pipeline::detector::Detector;
use haven_pipeline::{now_millis, resolve_with_manual_priority, tokenize};
use haven_vault::manifest::{Manifest, ManifestEntry};

use crate::routes::ApiError;
use crate::state::{ResponsesConversations, Shared};

const PROXY_SESSION: &str = "proxy";

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/v1/messages", post(anthropic))
        .route("/v1/messages/count_tokens", post(anthropic_count_tokens))
        .route("/v1/chat/completions", post(openai))
        .route("/v1/responses", post(responses))
        .route("/healthz", get(healthz))
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}

/// Anthropic Messages proxy - the HCV2-07 field-aware path. Only documented
/// content-bearing fields are tokenized; opaque envelope fields stay intact.
/// The upstream body is relayed as an unparsed byte stream, so streamed SSE
/// events keep their order and terminal event, and tool-use arguments stay
/// in placeholder space for the agent.
async fn anthropic(
    State(st): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    relay_messages(st, headers, body, "messages").await
}

/// `/v1/messages/count_tokens` shares the Messages envelope rules: the same
/// fields are tokenized, the same refusals apply, and the upstream token
/// count is relayed unchanged.
async fn anthropic_count_tokens(
    State(st): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    relay_messages(st, headers, body, "messages/count_tokens").await
}

async fn openai(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> Result<Response, ApiError> {
    pass(st, headers, &mut body).await
}

/// Codex Responses proxy (HCV2-08). Only the documented text-bearing input
/// fields are rewritten; opaque envelope fields stay intact. Continuation
/// via `previous_response_id` is validated against observed response IDs,
/// and tool-call/result pairing is enforced across turns. The response
/// body remains a byte stream so SSE event boundaries and terminal events
/// are preserved; a tap observes response IDs without altering bytes.
async fn responses(
    State(st): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let media_type = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or("").trim());
    if media_type != Some("application/json") {
        return Err(
            HavenError::PolicyDenied("Responses requests require application/json".into()).into(),
        );
    }
    let mut request: Value = serde_json::from_slice(&body).map_err(HavenError::Json)?;
    let previous_response_id = request
        .get("previous_response_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    {
        let mut conv = haven_pipeline::orchestrator::lock(&st.responses_conv);
        conv.validate_continuation(previous_response_id.as_deref())?;
    }
    let mut entries = Vec::new();
    tokenize_responses_request(
        &mut request,
        st.pipeline.detector.as_ref(),
        &st.pipeline.ns,
        &st.responses_conv,
        previous_response_id.as_deref(),
        &mut entries,
    )?;

    // Unknown/opaque fields are preserved, but they may not carry detectable
    // sensitive text past the gateway. This is the fail-closed tripwire for
    // fields the Responses walker intentionally does not rewrite.
    reject_sensitive_strings(&request, st.pipeline.detector.as_ref())?;
    let outbound = serde_json::to_vec(&request).map_err(HavenError::Json)?;

    let base = st
        .config
        .upstream
        .openai_base_url
        .clone()
        .ok_or_else(|| HavenError::Upstream("openai upstream not configured".into()))?;
    let base = base.trim_end_matches('/');
    // `openai_base_url` is documented with the version prefix included
    // (https://api.openai.com/v1), but accept a bare origin too so a local
    // provider stub can be pointed at either shape.
    let url = if base.ends_with("/v1") {
        format!("{base}/responses")
    } else {
        format!("{base}/v1/responses")
    };

    let doc_id = hex::encode(Sha256::digest(&outbound))[..16].to_string();
    if !entries.is_empty() {
        st.pipeline
            .ns_store
            .save(&haven_pipeline::orchestrator::lock(&st.pipeline.ns))?;
        st.pipeline.manifests.save(&Manifest {
            session: PROXY_SESSION.to_string(),
            doc_id: doc_id.clone(),
            version: 1,
            entries: entries.clone(),
        })?;
        haven_pipeline::orchestrator::lock(&st.pipeline.audit).append(
            "agent",
            "responses_tokenize",
            None,
            &serde_json::json!({ "placeholders": entries.len(), "request": doc_id }),
        )?;
    }

    let mut req = st.http.post(&url).body(outbound);
    // Protocol and Codex client-telemetry headers must reach the provider
    // unchanged (wire contract, observable behavior #2).
    for name in [
        "authorization",
        "content-type",
        "accept",
        "openai-beta",
        "x-stainless-retry-count",
        "x-stainless-arch",
        "x-stainless-arch-style",
        "x-stainless-lang",
        "x-stainless-os",
        "x-stainless-package-version",
        "x-stainless-runtime",
        "x-stainless-runtime-version",
        "x-stainless-timeout",
    ] {
        if let Some(value) = headers.get(name) {
            req = req.header(name, value);
        }
    }

    let upstream = req
        .send()
        .await
        .map_err(|e| HavenError::Upstream(e.to_string()))?;
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);

    let mut builder = Response::builder().status(status);
    for name in ["content-type", "cache-control"] {
        if let Some(value) = upstream.headers().get(name) {
            builder = builder.header(name, value);
        }
    }
    let tapped = TapStream::new(upstream.bytes_stream(), st.responses_conv.clone());
    let response = builder
        .body(Body::from_stream(tapped))
        .map_err(|e| HavenError::Upstream(format!("responses stream: {e}")))?;
    Ok(response)
}

/// Stream wrapper that observes response IDs and tool-call IDs while
/// forwarding bytes unchanged. Buffers only enough to recognize SSE
/// `data:` lines carrying response/tool events (and JSON `id` fields).
struct TapStream<S> {
    inner: S,
    conv: Arc<Mutex<ResponsesConversations>>,
    buffer: Vec<u8>,
    registered: HashSet<String>,
}

impl<S> TapStream<S> {
    fn new(inner: S, conv: Arc<Mutex<ResponsesConversations>>) -> Self {
        Self {
            inner,
            conv,
            buffer: Vec::new(),
            registered: HashSet::new(),
        }
    }

    fn observe(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
        while let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line);
            let (resp_id, call_ids) = extract_observed_ids(&text);
            let mut tracker = haven_pipeline::orchestrator::lock(&self.conv);
            if let Some(id) = resp_id {
                if self.registered.insert(id.clone()) {
                    tracker.register_response(id);
                }
            }
            for call_id in call_ids {
                tracker.register_tool_call(&call_id, None);
            }
        }
        if self.buffer.len() > 64 * 1024 {
            self.buffer.clear();
        }
    }
}

impl<S> Stream for TapStream<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    type Item = Result<Bytes, reqwest::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => {
                self.observe(&bytes);
                Poll::Ready(Some(Ok(bytes)))
            }
            other => other,
        }
    }
}

/// Extract (response_id, tool_call_ids) observed in one SSE/JSON line.
fn extract_observed_ids(line: &str) -> (Option<String>, Vec<String>) {
    let payload = line.strip_prefix("data:").map(str::trim).unwrap_or(line.trim());
    if payload.is_empty() || payload == "[DONE]" {
        return (None, Vec::new());
    }
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return (None, Vec::new());
    };
    let resp_id = value
        .get("response")
        .and_then(|r| r.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            if value.get("object").and_then(Value::as_str) == Some("response")
                || value.get("output").is_some()
            {
                value.get("id").and_then(Value::as_str).map(str::to_string)
            } else {
                None
            }
        });
    // Tool calls appear in streamed output items and in completed output.
    let mut call_ids = Vec::new();
    let mut collect = |v: &Value| {
        if v.get("type").and_then(Value::as_str) == Some("function_call") {
            if let Some(cid) = v.get("call_id").and_then(Value::as_str) {
                call_ids.push(cid.to_string());
            }
        }
    };
    if let Some(item) = value.get("item") {
        collect(item);
    }
    if let Some(output) = value
        .get("response")
        .and_then(|r| r.get("output"))
        .and_then(Value::as_array)
    {
        for item in output {
            collect(item);
        }
    }
    if let Some(output) = value.get("output").and_then(Value::as_array) {
        for item in output {
            collect(item);
        }
    }
    (resp_id, call_ids)
}

fn extract_response_id(line: &str) -> Option<String> {
    extract_observed_ids(line).0
}

fn tokenize_responses_request(
    request: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    conv: &Arc<Mutex<ResponsesConversations>>,
    previous_response_id: Option<&str>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    let object = request.as_object_mut().ok_or_else(|| {
        HavenError::PolicyDenied("Responses request must be a JSON object".into())
    })?;

    if let Some(instructions) = object.get_mut("instructions") {
        tokenize_responses_text(instructions, detector, ns, entries)?;
    }
    if let Some(input) = object.get_mut("input") {
        match input {
            Value::String(_) => tokenize_responses_text(input, detector, ns, entries)?,
            Value::Array(items) => {
                for item in items {
                    tokenize_responses_item(item, detector, ns, conv, previous_response_id, entries)?;
                }
            }
            _ => {
                return Err(
                    HavenError::PolicyDenied("unsupported Responses input shape".into()).into(),
                );
            }
        }
    }
    Ok(())
}

fn tokenize_responses_item(
    item: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    conv: &Arc<Mutex<ResponsesConversations>>,
    previous_response_id: Option<&str>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    if let Value::String(_) = item {
        return tokenize_responses_text(item, detector, ns, entries);
    }
    let object = item
        .as_object_mut()
        .ok_or_else(|| HavenError::PolicyDenied("unsupported Responses input item".into()))?;
    // The Responses API accepts message objects with only `role` and
    // `content`; `type: "message"` is optional in this shorthand form
    // (Codex sends it this way).
    if !object.contains_key("type") && object.contains_key("role") {
        return tokenize_responses_message(object, detector, ns, entries);
    }
    let item_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| HavenError::PolicyDenied("untyped Responses input item".into()))?;

    match item_type {
        "message" => tokenize_responses_message(object, detector, ns, entries)?,
        "function_call_output" => {
            // Pairing enforcement (HCV2-08): the result must reference a
            // previously registered call; duplicates fail closed. The
            // `call_id` itself is opaque protocol state and stays intact.
            let call_id = object
                .get("call_id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    HavenError::PolicyDenied("Responses function output has no call_id".into())
                })?
                .to_string();
            {
                let mut tracker = haven_pipeline::orchestrator::lock(conv);
                tracker.complete_tool_call(&call_id)?;
            }
            let output = object.get_mut("output").ok_or_else(|| {
                HavenError::PolicyDenied("Responses function output is missing".into())
            })?;
            tokenize_responses_text(output, detector, ns, entries)?;
        }
        "function_call" => {
            // Register the call for later pairing validation, then
            // tokenize its arguments (the only text-bearing field).
            let call_id = object.get("call_id").and_then(Value::as_str).map(str::to_string);
            if let Some(call_id) = call_id {
                let mut tracker = haven_pipeline::orchestrator::lock(conv);
                tracker.register_tool_call(&call_id, previous_response_id);
            }
            let arguments = object.get_mut("arguments").ok_or_else(|| {
                HavenError::PolicyDenied("Responses function arguments are missing".into())
            })?;
            tokenize_responses_text(arguments, detector, ns, entries)?;
        }
        // These are protocol state or opaque reasoning records. They are
        // preserved exactly and still covered by the generic tripwire below.
        "reasoning" | "item_reference" => {}
        _ => {
            return Err(
                HavenError::PolicyDenied("unsupported Responses input item type".into()).into(),
            );
        }
    }
    Ok(())
}

fn tokenize_responses_message(
    object: &mut serde_json::Map<String, Value>,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    let role = object
        .get("role")
        .and_then(Value::as_str)
        .ok_or_else(|| HavenError::PolicyDenied("Responses message has no valid role".into()))?;
    if !matches!(role, "system" | "developer" | "user" | "assistant") {
        return Err(HavenError::PolicyDenied("unsupported Responses message role".into()).into());
    }
    let content = object
        .get_mut("content")
        .ok_or_else(|| HavenError::PolicyDenied("Responses message has no content".into()))?;
    tokenize_responses_content(content, detector, ns, entries)
}

fn tokenize_responses_content(
    content: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    match content {
        Value::String(_) => tokenize_responses_text(content, detector, ns, entries),
        Value::Array(blocks) => {
            for block in blocks {
                let object = block.as_object_mut().ok_or_else(|| {
                    HavenError::PolicyDenied("unsupported Responses content block".into())
                })?;
                match object.get("type").and_then(Value::as_str) {
                    Some("input_text") | Some("text") => {
                        let text = object.get_mut("text").ok_or_else(|| {
                            HavenError::PolicyDenied("Responses text block has no text".into())
                        })?;
                        tokenize_responses_text(text, detector, ns, entries)?;
                    }
                    // Image/file payloads need a dedicated decoder and review
                    // policy. Never forward them unscanned.
                    _ => {
                        return Err(HavenError::PolicyDenied(
                            "unsupported Responses content block type".into(),
                        )
                        .into());
                    }
                }
            }
            Ok(())
        }
        _ => Err(HavenError::PolicyDenied("unsupported Responses content shape".into()).into()),
    }
}

fn tokenize_responses_text(
    value: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    let text = value
        .as_str()
        .ok_or_else(|| HavenError::PolicyDenied("Responses text field is not a string".into()))?;
    let detections = resolve_with_manual_priority(detector.detect(text));
    let mut namespace = haven_pipeline::orchestrator::lock(ns);
    let clean = tokenize(
        text,
        &detections,
        PROXY_SESSION,
        &mut namespace,
        now_millis(),
    );
    *value = Value::String(clean.clean_text);
    entries.extend(clean.entries);
    Ok(())
}

/// Final tripwire over a transformed request (wire contract observable
/// behavior #3): opaque fields are preserved, but detectable sensitive text
/// may not survive in ANY field, including the ones the field-aware walker
/// intentionally does not rewrite.
fn reject_sensitive_strings(value: &Value, detector: &dyn Detector) -> Result<(), ApiError> {
    match value {
        Value::String(text) if !detector.detect(text).is_empty() => Err(HavenError::PolicyDenied(
            "sensitive text remains in a field this gateway does not rewrite".into(),
        )
        .into()),
        Value::Array(items) => {
            for item in items {
                reject_sensitive_strings(item, detector)?;
            }
            Ok(())
        }
        Value::Object(fields) => {
            for field in fields.values() {
                reject_sensitive_strings(field, detector)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Chat Completions keeps the historical generic pass shape (the wire
/// contract exclusions leave Chat Completions optional): every request
/// string is tokenized and every response string is restored from the
/// request's manifest.
async fn pass(st: Shared, headers: HeaderMap, body: &mut Value) -> Result<Response, ApiError> {
    let base = st
        .config
        .upstream
        .openai_base_url
        .clone()
        .ok_or_else(|| HavenError::Upstream("openai upstream not configured".into()))?;

    // 1) tokenize every string in the request body
    let mut entries: Vec<ManifestEntry> = Vec::new();
    tokenize_value(
        body,
        st.pipeline.detector.as_ref(),
        &st.pipeline.ns,
        &mut entries,
    );
    // Newly minted placeholders must survive a gateway restart with the same
    // matter-scoped indices (R24).
    st.pipeline
        .ns_store
        .save(&haven_pipeline::orchestrator::lock(&st.pipeline.ns))?;

    let doc_id = hex::encode(Sha256::digest(
        serde_json::to_vec(body)
            .map_err(HavenError::Json)?
            .as_slice(),
    ))[..16]
        .to_string();

    if !entries.is_empty() {
        st.pipeline
            .manifests
            .save(&Manifest {
                session: PROXY_SESSION.to_string(),
                doc_id: doc_id.clone(),
                version: 1,
                entries: entries.clone(),
            })
            .map_err(ApiError::from)?;
        haven_pipeline::orchestrator::lock(&st.pipeline.audit)
            .append(
                "agent",
                "proxy_tokenize",
                None,
                &serde_json::json!({ "target": "openai", "placeholders": entries.len(), "request": doc_id }),
            )
            .map_err(ApiError::from)?;
    }

    // 2) forward with the agent's provider credentials
    let url = format!("{}/v1/chat/completions", base.trim_end_matches('/'));
    let mut req = st.http.post(&url).json(body);
    for name in ["authorization", "x-api-key", "anthropic-version"] {
        if let Some(v) = headers.get(name) {
            req = req.header(name, v);
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| HavenError::Upstream(e.to_string()))?;
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut out: Value = resp
        .json()
        .await
        .map_err(|e| HavenError::Upstream(format!("upstream returned non-JSON: {e}")))?;

    // 3) restore the response from the request's manifest entries
    restore_value(&mut out, &entries);
    if !entries.is_empty() {
        haven_pipeline::orchestrator::lock(&st.pipeline.audit)
            .append(
                "agent",
                "proxy_restore",
                None,
                &serde_json::json!({ "target": "openai", "placeholders": entries.len(), "status": status.as_u16() }),
            )
            .map_err(ApiError::from)?;
    }
    info!(target = "openai", placeholders = entries.len(), %status, "proxied");
    Ok((status, Json(out)).into_response())
}

fn tokenize_value(
    v: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) {
    match v {
        Value::Object(map) => {
            for val in map.values_mut() {
                tokenize_value(val, detector, ns, entries);
            }
        }
        Value::Array(arr) => {
            for val in arr.iter_mut() {
                tokenize_value(val, detector, ns, entries);
            }
        }
        Value::String(s) => {
            let resolved = resolve_with_manual_priority(detector.detect(s));
            if resolved.is_empty() {
                return;
            }
            let mut guard = haven_pipeline::orchestrator::lock(ns);
            let doc = tokenize(s, &resolved, PROXY_SESSION, &mut guard, now_millis());
            *s = doc.clean_text;
            entries.extend(doc.entries);
        }
        _ => {}
    }
}

fn restore_value(v: &mut Value, entries: &[ManifestEntry]) {
    match v {
        Value::Object(map) => {
            for val in map.values_mut() {
                restore_value(val, entries);
            }
        }
        Value::Array(arr) => {
            for val in arr.iter_mut() {
                restore_value(val, entries);
            }
        }
        Value::String(s) => {
            let mut cur = s.clone();
            for e in entries {
                if cur.contains(&e.placeholder) {
                    cur = cur.replace(&e.placeholder, &e.original);
                }
            }
            *s = cur;
        }
        _ => {}
    }
}

/// Shared Messages relay for `/v1/messages` and `/v1/messages/count_tokens`:
/// transform known fields, tripwire the transformed envelope, persist the
/// namespace/manifest/audit BEFORE any provider call, then relay the upstream
/// body as an unparsed stream.
async fn relay_messages(
    st: Shared,
    headers: HeaderMap,
    body: Bytes,
    route: &str,
) -> Result<Response, ApiError> {
    let surface = if route == "messages" {
        "Messages"
    } else {
        "token counting"
    };
    let mut request = parse_json_request(&headers, &body, surface)?;

    // 1) rewrite documented content-bearing fields only
    let mut entries = Vec::new();
    tokenize_messages_request(
        &mut request,
        st.pipeline.detector.as_ref(),
        &st.pipeline.ns,
        &mut entries,
    )?;

    // 2) final tripwire over the whole transformed envelope (wire contract
    // observable behavior #3): opaque fields are preserved, but detectable
    // sensitive text may not survive anywhere in the request.
    reject_sensitive_strings(&request, st.pipeline.detector.as_ref())?;
    let outbound = serde_json::to_vec(&request).map_err(HavenError::Json)?;

    let base = st
        .config
        .upstream
        .anthropic_base_url
        .clone()
        .ok_or_else(|| HavenError::Upstream("anthropic upstream not configured".into()))?;
    // The base URL is documented with the version prefix included
    // (https://api.anthropic.com/v1), but accept a bare origin too so a local
    // provider stub can be pointed at either shape.
    let base = base.trim_end_matches('/');
    let url = if base.ends_with("/v1") {
        format!("{base}/{route}")
    } else {
        format!("{base}/v1/{route}")
    };

    // 3) persist before forwarding: the placeholder namespace must survive a
    // restart with the same matter-scoped indices, and the manifest/audit
    // record what left the machine (HCV2-06 + wire contract #3).
    let doc_id = hex::encode(Sha256::digest(&outbound))[..16].to_string();
    if !entries.is_empty() {
        st.pipeline
            .ns_store
            .save(&haven_pipeline::orchestrator::lock(&st.pipeline.ns))?;
        st.pipeline.manifests.save(&Manifest {
            session: PROXY_SESSION.to_string(),
            doc_id: doc_id.clone(),
            version: 1,
            entries: entries.clone(),
        })?;
        haven_pipeline::orchestrator::lock(&st.pipeline.audit).append(
            "agent",
            "messages_tokenize",
            None,
            &serde_json::json!({ "placeholders": entries.len(), "request": doc_id, "route": route }),
        )?;
    }

    // 4) forward with the agent's provider credentials
    let mut req = st.http.post(&url).body(outbound);
    // Anthropic protocol headers must reach the provider unchanged (wire
    // contract observable behavior #2).
    for name in [
        "authorization",
        "x-api-key",
        "anthropic-version",
        "anthropic-beta",
        "content-type",
        "accept",
    ] {
        if let Some(value) = headers.get(name) {
            req = req.header(name, value);
        }
    }

    let upstream = req
        .send()
        .await
        .map_err(|e| HavenError::Upstream(e.to_string()))?;
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);

    // 5) relay the upstream body untouched: SSE events keep their order and
    // their terminal event when streaming, JSON stays intact otherwise, and
    // no restoration puts originals back into agent-visible responses.
    let mut builder = Response::builder().status(status);
    for name in ["content-type", "cache-control"] {
        if let Some(value) = upstream.headers().get(name) {
            builder = builder.header(name, value);
        }
    }
    let response = builder
        .body(Body::from_stream(upstream.bytes_stream()))
        .map_err(|e| HavenError::Upstream(format!("messages stream: {e}")))?;
    Ok(response)
}

/// A Messages request must be JSON; a parse failure fails closed before any
/// upstream call.
fn parse_json_request(headers: &HeaderMap, body: &[u8], surface: &str) -> Result<Value, ApiError> {
    let media_type = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or("").trim());
    if media_type != Some("application/json") {
        return Err(HavenError::PolicyDenied(format!(
            "{surface} requests require application/json"
        ))
        .into());
    }
    serde_json::from_slice::<Value>(body)
        .map_err(HavenError::Json)
        .map_err(ApiError::from)
}

fn tokenize_messages_request(
    request: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    let object = request
        .as_object_mut()
        .ok_or_else(|| HavenError::PolicyDenied("Messages request must be a JSON object".into()))?;

    if let Some(system) = object.get_mut("system") {
        tokenize_messages_system(system, detector, ns, entries)?;
    }
    let messages = object
        .get_mut("messages")
        .ok_or_else(|| HavenError::PolicyDenied("Messages request has no messages array".into()))?;
    let items = messages
        .as_array_mut()
        .ok_or_else(|| HavenError::PolicyDenied("Messages field must be an array".into()))?;
    for message in items.iter_mut() {
        tokenize_messages_message(message, detector, ns, entries)?;
    }
    Ok(())
}

/// `system` is either a plain string or an array of text blocks carrying
/// cache controls; only the text itself is rewritten.
fn tokenize_messages_system(
    system: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    match system {
        Value::String(_) => tokenize_messages_text(system, detector, ns, entries),
        Value::Array(blocks) => {
            for block in blocks.iter_mut() {
                let object = block.as_object_mut().ok_or_else(|| {
                    HavenError::PolicyDenied("unsupported Messages system block".into())
                })?;
                match object.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let text = object.get_mut("text").ok_or_else(|| {
                            HavenError::PolicyDenied(
                                "Messages system text block has no text".into(),
                            )
                        })?;
                        tokenize_messages_text(text, detector, ns, entries)?;
                    }
                    _ => {
                        return Err(HavenError::PolicyDenied(
                            "unsupported Messages system block type".into(),
                        )
                        .into());
                    }
                }
            }
            Ok(())
        }
        _ => Err(HavenError::PolicyDenied("unsupported Messages system shape".into()).into()),
    }
}

fn tokenize_messages_message(
    message: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    let object = message
        .as_object_mut()
        .ok_or_else(|| HavenError::PolicyDenied("Messages entry must be an object".into()))?;
    if !matches!(object.get("role"), Some(Value::String(_))) {
        return Err(HavenError::PolicyDenied("Messages entry has no role".into()).into());
    }
    let content = object
        .get_mut("content")
        .ok_or_else(|| HavenError::PolicyDenied("Messages entry has no content".into()))?;
    tokenize_messages_content(content, detector, ns, entries)
}

fn tokenize_messages_content(
    content: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    match content {
        Value::String(_) => tokenize_messages_text(content, detector, ns, entries),
        Value::Array(blocks) => {
            for block in blocks.iter_mut() {
                tokenize_messages_block(block, detector, ns, entries)?;
            }
            Ok(())
        }
        _ => Err(HavenError::PolicyDenied("unsupported Messages content shape".into()).into()),
    }
}

fn tokenize_messages_block(
    block: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    let object = block
        .as_object_mut()
        .ok_or_else(|| HavenError::PolicyDenied("unsupported Messages content block".into()))?;
    match object.get("type").and_then(Value::as_str) {
        Some("text") => {
            let text = object.get_mut("text").ok_or_else(|| {
                HavenError::PolicyDenied("Messages text block has no text".into())
            })?;
            tokenize_messages_text(text, detector, ns, entries)
        }
        Some("tool_use") => {
            // The tool name and id stay byte-identical; only string values
            // inside `input` are tokenized.
            let input = object.get_mut("input").ok_or_else(|| {
                HavenError::PolicyDenied("Messages tool_use block has no input".into())
            })?;
            tokenize_messages_tool_input(input, detector, ns, entries)
        }
        Some("tool_result") => {
            // `tool_use_id` and `is_error` stay intact; only the result
            // payload is rewritten.
            if let Some(content) = object.get_mut("content") {
                tokenize_messages_content(content, detector, ns, entries)?;
            }
            Ok(())
        }
        // Thinking signatures and encrypted reasoning are opaque protocol
        // records: preserved exactly and still covered by the tripwire.
        Some("thinking") | Some("redacted_thinking") => Ok(()),
        // Images, documents and unknown block types need a dedicated decoder
        // and review policy. Never forward them unscanned.
        _ => Err(HavenError::PolicyDenied("unsupported Messages content block type".into()).into()),
    }
}

/// Tool-use input is arbitrary JSON: rewrite every string value inside it,
/// keeping keys and non-string values exactly as they arrived.
fn tokenize_messages_tool_input(
    input: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    match input {
        Value::String(_) => tokenize_messages_text(input, detector, ns, entries),
        Value::Object(fields) => {
            for value in fields.values_mut() {
                tokenize_messages_tool_input(value, detector, ns, entries)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                tokenize_messages_tool_input(item, detector, ns, entries)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn tokenize_messages_text(
    value: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    let text = value
        .as_str()
        .ok_or_else(|| HavenError::PolicyDenied("Messages text field is not a string".into()))?;
    let detections = resolve_with_manual_priority(detector.detect(text));
    let mut namespace = haven_pipeline::orchestrator::lock(ns);
    let clean = tokenize(
        text,
        &detections,
        PROXY_SESSION,
        &mut namespace,
        now_millis(),
    );
    *value = Value::String(clean.clean_text);
    entries.extend(clean.entries);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use haven_common::model::{Detection, EntityKind, Recognizer};
    use haven_pipeline::RulePacks;

    #[test]
    fn proxy_value_roundtrip() {
        let packs = RulePacks::new().expect("packs");
        let mut body = serde_json::json!({
            "model": "claude-test",
            "messages": [
                { "role": "user", "content": "Mail ada@example.invalid about GB82 WEST 1234 5698 7654 32" },
                { "role": "user", "content": [{ "type": "text", "text": "reach billing@example.invalid" }] }
            ]
        });
        let ns = Arc::new(Mutex::new(SessionNS::new()));
        let mut entries = Vec::new();
        tokenize_value(&mut body, &packs, &ns, &mut entries);
        let serialized = body.to_string();
        assert!(!serialized.contains("ada@example.invalid"));
        assert!(serialized.contains("<Email_"));
        // placeholders must survive deep into nested content blocks
        assert!(serialized.contains("<Email_1>") || serialized.contains("<Email_0>"));
        // restore puts the originals back
        restore_value(&mut body, &entries);
        assert_eq!(
            body["messages"][0]["content"],
            "Mail ada@example.invalid about GB82 WEST 1234 5698 7654 32"
        );
        assert_eq!(
            body["messages"][1]["content"][0]["text"],
            "reach billing@example.invalid"
        );
    }

    #[test]
    fn detection_helper_manual_priority_in_proxy_path() {
        let d = Detection {
            kind: EntityKind::Person,
            start: 0,
            end: 4,
            score: 1.0,
            recognizer: Recognizer::Manual,
        };
        let r = resolve_with_manual_priority(vec![d]);
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn extract_response_id_from_sse_lines() {
        assert_eq!(
            extract_response_id(
                "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"status\":\"in_progress\"}}"
            ),
            Some("resp_1".to_string())
        );
        assert_eq!(
            extract_response_id(
                "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_2\"}}"
            ),
            Some("resp_2".to_string())
        );
        assert_eq!(
            extract_response_id(
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}"
            ),
            None
        );
        assert_eq!(extract_response_id("data: [DONE]"), None);
        assert_eq!(extract_response_id("event: response.created"), None);
        assert_eq!(
            extract_response_id("{\"id\":\"resp_3\",\"object\":\"response\",\"output\":[]}"),
            Some("resp_3".to_string())
        );
        // Tool-call observation from streamed output items.
        let (rid, calls) = extract_observed_ids(
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"item_call\",\"type\":\"function_call\",\"call_id\":\"call_lookup\",\"name\":\"lookup_record\",\"arguments\":\"{}\"}}",
        );
        assert_eq!(rid, None);
        assert_eq!(calls, vec!["call_lookup".to_string()]);
    }

    #[test]
    fn conversation_continuation_and_tool_pairing() {
        let mut conv = ResponsesConversations::new();
        conv.validate_continuation(Some("resp_a")).expect("cold ok");
        conv.register_response("resp_b");
        conv.validate_continuation(Some("resp_b")).expect("known ok");
        assert!(conv.validate_continuation(Some("resp_forged")).is_err());
        conv.validate_continuation(None).expect("none ok");
        conv.register_tool_call("call_1", Some("resp_a"));
        assert!(conv.has_tool_call("call_1"));
        conv.complete_tool_call("call_1").expect("complete ok");
        assert!(conv.complete_tool_call("call_1").is_err());
        assert!(conv.complete_tool_call("call_nope").is_err());
    }

    #[test]
    fn responses_message_shorthand_tokenizes() {
        let packs = RulePacks::new().expect("packs");
        let ns = Arc::new(Mutex::new(SessionNS::new()));
        let conv = Arc::new(Mutex::new(ResponsesConversations::new()));
        let mut request = serde_json::json!({
            "model": "gpt-test",
            "input": [
                { "role": "user", "content": "contact ada@example.invalid" },
                { "type": "message", "role": "assistant", "content": [{ "type": "input_text", "text": "billing@example.invalid" }] }
            ]
        });
        let mut entries = Vec::new();
        tokenize_responses_request(&mut request, &packs, &ns, &conv, None, &mut entries)
            .expect("shorthand tokenizes");
        let serialized = request.to_string();
        assert!(!serialized.contains("ada@example.invalid"));
        assert!(!serialized.contains("billing@example.invalid"));
        assert!(serialized.contains("<Email_"));
        assert!(!entries.is_empty());
    }
}
