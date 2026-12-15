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
//! the boundary (PRD chapter 8, trust boundaries). The Messages relay still
//! fails closed locally when the caller presents no provider credential at
//! all (`x-api-key` or `authorization` missing/empty): such a request can
//! never be forwarded, and the refusal happens before any tokenization,
//! persistence or upstream call. The gateway checks credential presence
//! only - it holds no provider key of its own to validate against, and it
//! never substitutes one.

use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::info;

use haven_common::error::HavenError;
use haven_common::session::SessionNS;
use haven_pipeline::detector::Detector;
use haven_pipeline::{now_millis, resolve_with_manual_priority, tokenize};
use haven_vault::manifest::{Manifest, ManifestEntry};

use crate::routes::ApiError;
use crate::state::Shared;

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

/// Codex Responses proxy. Only the documented text-bearing input fields are
/// rewritten; opaque envelope fields stay intact. The response body remains
/// a byte stream so SSE event boundaries and terminal events are preserved.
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
    let mut entries = Vec::new();
    tokenize_responses_request(
        &mut request,
        st.pipeline.detector.as_ref(),
        &st.pipeline.ns,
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
    for name in ["content-type", "cache-control", "request-id"] {
        if let Some(value) = upstream.headers().get(name) {
            builder = builder.header(name, value);
        }
    }
    let response = builder
        .body(Body::from_stream(upstream.bytes_stream()))
        .map_err(|e| HavenError::Upstream(format!("responses stream: {e}")))?;
    Ok(response)
}

fn tokenize_responses_request(
    request: &mut Value,
    detector: &dyn Detector,
    ns: &Arc<Mutex<SessionNS>>,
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
                    tokenize_responses_item(item, detector, ns, entries)?;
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
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), ApiError> {
    if let Value::String(_) = item {
        return tokenize_responses_text(item, detector, ns, entries);
    }
    let object = item
        .as_object_mut()
        .ok_or_else(|| HavenError::PolicyDenied("unsupported Responses input item".into()))?;
    let item_type = object.get("type").and_then(Value::as_str);
    // Easy input messages may omit `type` entirely; an item carrying a
    // role/content but no type is still a message whose content must be
    // tokenized, never an opaque record to wave through.
    let is_message = item_type == Some("message")
        || (item_type.is_none() && (object.contains_key("role") || object.contains_key("content")));
    if is_message {
        let content = object
            .get_mut("content")
            .ok_or_else(|| HavenError::PolicyDenied("Responses message has no content".into()))?;
        tokenize_responses_content(content, detector, ns, entries)?;
        return Ok(());
    }
    let item_type =
        item_type.ok_or_else(|| HavenError::PolicyDenied("untyped Responses input item".into()))?;

    match item_type {
        "function_call_output" => {
            let output = object.get_mut("output").ok_or_else(|| {
                HavenError::PolicyDenied("Responses function output is missing".into())
            })?;
            tokenize_responses_text(output, detector, ns, entries)?;
        }
        "function_call" => {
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
    // 0) authentication presence check, before any parsing or forwarding:
    // a request with no provider credential at all fails closed locally.
    require_provider_credentials(route, &headers)?;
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

    // 5) relay the upstream body untouched: SSE events keep their order and
    // their terminal event when streaming, JSON stays intact otherwise, and
    // no restoration puts originals back into agent-visible responses.
    let mut builder = Response::builder().status(status);
    for name in ["content-type", "cache-control", "request-id"] {
        if let Some(value) = upstream.headers().get(name) {
            builder = builder.header(name, value);
        }
    }
    let response = builder
        .body(Body::from_stream(upstream.bytes_stream()))
        .map_err(|e| HavenError::Upstream(format!("messages stream: {e}")))?;
    Ok(response)
}

/// Fail closed when the caller presents no provider credential at all.
/// The gateway forwards the agent's own `x-api-key` / `authorization`
/// unchanged and holds no provider key to validate against, so this is a
/// presence check (non-empty after trimming), never a validation oracle:
/// the refusal is a fixed rule label and echoes no header value.
fn require_provider_credentials(route: &str, headers: &HeaderMap) -> Result<(), ApiError> {
    let presented = ["x-api-key", "authorization"].iter().any(|name| {
        headers
            .get(*name)
            .and_then(|value| value.to_str().ok())
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
    });
    if presented {
        Ok(())
    } else {
        Err(
            HavenError::Unauthorized(format!("{route} requests require provider credentials"))
                .into(),
        )
    }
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

    // The envelope must name its model: a missing, blank or non-string
    // model is a malformed Messages request and fails closed here instead
    // of being forwarded for the provider to reject. The value itself is
    // preserved byte-semantically and never inspected beyond this shape.
    match object.get("model") {
        Some(Value::String(model)) if !model.trim().is_empty() => {}
        _ => return Err(HavenError::PolicyDenied("Messages request has no model".into()).into()),
    }
    if let Some(system) = object.get_mut("system") {
        tokenize_messages_system(system, detector, ns, entries)?;
    }
    let messages = object
        .get_mut("messages")
        .ok_or_else(|| HavenError::PolicyDenied("Messages request has no messages array".into()))?;
    let items = messages
        .as_array_mut()
        .ok_or_else(|| HavenError::PolicyDenied("Messages field must be an array".into()))?;
    if items.is_empty() {
        return Err(HavenError::PolicyDenied("Messages request has no messages".into()).into());
    }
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
    fn provider_credentials_presence_check() {
        let mut headers = HeaderMap::new();
        let refused = require_provider_credentials("messages", &headers)
            .expect_err("no headers at all must refuse");
        assert!(matches!(refused.0, HavenError::Unauthorized(_)));
        let rendered = refused.0.to_string();
        assert!(
            !rendered.contains("messages_token"),
            "refusal echoes nothing"
        );

        headers.insert("x-api-key", "synthetic-key".parse().expect("header value"));
        assert!(require_provider_credentials("messages", &headers).is_ok());
        assert!(
            require_provider_credentials("messages/count_tokens", &headers).is_ok(),
            "count_tokens shares the check"
        );

        let mut blank = HeaderMap::new();
        blank.insert("authorization", "   ".parse().expect("blank header"));
        assert!(
            require_provider_credentials("messages", &blank).is_err(),
            "whitespace-only credential must refuse"
        );

        let mut bearer = HeaderMap::new();
        bearer.insert(
            "authorization",
            "Bearer synthetic-token".parse().expect("header value"),
        );
        assert!(require_provider_credentials("messages", &bearer).is_ok());
    }

    #[test]
    fn detection_helper_manual_priority_in_proxy_path() {
        // sanity: resolve keeps manual over auto (see detector tests for depth)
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
}
