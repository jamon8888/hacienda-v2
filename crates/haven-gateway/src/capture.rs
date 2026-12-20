//! Local egress-capture harness (HCV2-01, issue #2): a loopback provider
//! stub that records exactly what would leave the machine, plus the canary
//! report that enumerates every seeded canary occurrence across the
//! captured surfaces (URL, header names, header values, body, client-visible
//! responses and the error path).
//!
//! Safety posture: this module is development tooling. It never calls out to
//! a network host by itself - the stub only *answers* requests on a loopback
//! listener, fixtures are synthetic canaries, and nothing here reads live
//! client configuration or provider credentials.

use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use haven_pipeline::now_millis;

/// One outbound provider request as the stub observed it. Headers keep the
/// iteration order; hex fields preserve bytes that are not valid UTF-8.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapturedRequest {
    pub seq: usize,
    pub method: String,
    /// Path + query exactly as received (the URL surface).
    pub uri: String,
    /// `(lowercase name, value)` pairs in arrival order.
    pub headers: Vec<(String, String)>,
    pub header_value_hex: Vec<String>,
    pub body: String,
    pub body_hex: String,
    pub body_sha256: String,
    pub body_bytes: usize,
    pub captured_at_ms: u64,
}

/// Where captured requests go: memory (tests/harness) and optionally an
/// NDJSON file (the standalone `provider-stub` binary).
#[derive(Clone)]
pub struct CaptureStore {
    inner: Arc<Mutex<Vec<CapturedRequest>>>,
    sink: Option<Arc<Mutex<PathBuf>>>,
}

impl CaptureStore {
    pub fn memory() -> Self {
        CaptureStore {
            inner: Arc::new(Mutex::new(Vec::new())),
            sink: None,
        }
    }

    pub fn with_ndjson_sink(path: PathBuf) -> Self {
        CaptureStore {
            inner: Arc::new(Mutex::new(Vec::new())),
            sink: Some(Arc::new(Mutex::new(path))),
        }
    }

    pub fn record(&self, method: &str, uri: &str, headers: Vec<(String, String)>, body: &[u8]) {
        let header_value_hex = headers
            .iter()
            .map(|(_, value)| hex::encode(value.as_bytes()))
            .collect();
        self.record_with_header_bytes(method, uri, headers, header_value_hex, body);
    }

    fn record_with_header_bytes(
        &self,
        method: &str,
        uri: &str,
        headers: Vec<(String, String)>,
        header_value_hex: Vec<String>,
        body: &[u8],
    ) {
        let mut guard = self.inner.lock().expect("capture lock");
        let captured = CapturedRequest {
            seq: guard.len() + 1,
            method: method.to_string(),
            uri: uri.to_string(),
            headers,
            header_value_hex,
            body: String::from_utf8_lossy(body).into_owned(),
            body_hex: hex::encode(body),
            body_sha256: hex::encode(Sha256::digest(body)),
            body_bytes: body.len(),
            captured_at_ms: now_millis(),
        };
        if let Some(sink) = &self.sink {
            let path = sink.lock().expect("sink lock").clone();
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .expect("open capture sink");
            let line = serde_json::to_string(&captured).expect("serialize capture");
            writeln!(file, "{line}").expect("write capture sink");
        }
        guard.push(captured);
    }

    pub fn snapshot(&self) -> Vec<CapturedRequest> {
        self.inner.lock().expect("capture lock").clone()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().expect("capture lock").len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// True when captures are also streamed to the NDJSON sink.
    #[must_use]
    pub fn has_sink(&self) -> bool {
        self.sink.is_some()
    }
}

/// A seeded synthetic canary. `needles` are the exact substrings scanned in
/// every capture surface (defaults to the canary value itself).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CanarySpec {
    pub id: String,
    pub value: String,
    #[serde(default)]
    pub needles: Vec<String>,
    /// Where the fixture seeds it, e.g. ["prompt", "tool argument"].
    #[serde(default)]
    pub seeded_in: Vec<String>,
}

impl CanarySpec {
    fn scan_needles(&self) -> &[String] {
        if self.needles.is_empty() {
            std::slice::from_ref(&self.value)
        } else {
            &self.needles
        }
    }
}

/// One occurrence of one canary needle on one surface.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CanaryOccurrence {
    pub canary: String,
    pub needle: String,
    /// `inbound_request_body`, `outbound_url`, `outbound_header_name`,
    /// `outbound_header_value`, `outbound_body`, `response_body`,
    /// `error_body`.
    pub surface: String,
    /// 1-based replay turn (capture sequence for outbound surfaces).
    pub turn: usize,
    pub offset: usize,
}

/// The canary report: every seeded canary, enumerated per surface. The
/// replay harness asserts `outbound`, `responses` and `errors` are empty
/// while `inbound` is not (proof the canaries were actually seeded).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CanaryReport {
    pub canaries: Vec<CanarySpec>,
    pub inbound: Vec<CanaryOccurrence>,
    pub outbound: Vec<CanaryOccurrence>,
    pub responses: Vec<CanaryOccurrence>,
    pub errors: Vec<CanaryOccurrence>,
}

/// A client-visible gateway response (status + body) collected by the
/// replay harness; 4xx/5xx entries feed the error-path bucket.
#[derive(Clone, Debug)]
pub struct ObservedResponse {
    pub turn: usize,
    pub status: u16,
    pub body: String,
}

impl CanaryReport {
    /// Build the full report: scan the client-side (inbound) request bodies,
    /// the stub's outbound captures, and the client-visible responses
    /// (splitting 4xx/5xx into the error-path bucket).
    pub fn build(
        canaries: &[CanarySpec],
        inbound_bodies: &[String],
        captures: &[CapturedRequest],
        responses: &[ObservedResponse],
    ) -> CanaryReport {
        let mut report = CanaryReport {
            canaries: canaries.to_vec(),
            ..CanaryReport::default()
        };
        for spec in canaries {
            for needle in spec.scan_needles() {
                // Inbound: occurrences are expected here (the client session
                // legitimately contains the seeds).
                for (turn, body) in inbound_bodies.iter().enumerate() {
                    for (offset, _) in match_indices(body, needle) {
                        report.inbound.push(CanaryOccurrence {
                            canary: spec.id.clone(),
                            needle: needle.clone(),
                            surface: "inbound_request_body".into(),
                            turn: turn + 1,
                            offset,
                        });
                    }
                }
                // Outbound: URL, header names, header values, body.
                for capture in captures {
                    for (offset, _) in match_indices(&capture.uri, needle) {
                        report.outbound.push(CanaryOccurrence {
                            canary: spec.id.clone(),
                            needle: needle.clone(),
                            surface: "outbound_url".into(),
                            turn: capture.seq,
                            offset,
                        });
                    }
                    for (name, value) in &capture.headers {
                        for (offset, _) in match_indices(name, needle) {
                            report.outbound.push(CanaryOccurrence {
                                canary: spec.id.clone(),
                                needle: needle.clone(),
                                surface: "outbound_header_name".into(),
                                turn: capture.seq,
                                offset,
                            });
                        }
                        for (offset, _) in match_indices(value, needle) {
                            report.outbound.push(CanaryOccurrence {
                                canary: spec.id.clone(),
                                needle: needle.clone(),
                                surface: "outbound_header_value".into(),
                                turn: capture.seq,
                                offset,
                            });
                        }
                    }
                    for (offset, _) in match_indices(&capture.body, needle) {
                        report.outbound.push(CanaryOccurrence {
                            canary: spec.id.clone(),
                            needle: needle.clone(),
                            surface: "outbound_body".into(),
                            turn: capture.seq,
                            offset,
                        });
                    }
                }
                // Client-visible path: responses and the error path.
                for response in responses {
                    let is_error = response.status >= 400;
                    for (offset, _) in match_indices(&response.body, needle) {
                        let occurrence = CanaryOccurrence {
                            canary: spec.id.clone(),
                            needle: needle.clone(),
                            surface: if is_error {
                                "error_body".into()
                            } else {
                                "response_body".into()
                            },
                            turn: response.turn,
                            offset,
                        };
                        if is_error {
                            report.errors.push(occurrence);
                        } else {
                            report.responses.push(occurrence);
                        }
                    }
                }
            }
        }
        report
    }

    /// Compact machine-readable summary for evidence records.
    #[must_use]
    pub fn summary(&self) -> serde_json::Value {
        json!({
            "seeded_canaries": self.canaries.len(),
            "inbound_occurrences": self.inbound.len(),
            "outbound_occurrences": self.outbound.len(),
            "response_occurrences": self.responses.len(),
            "error_occurrences": self.errors.len(),
            "outbound_by_surface": count_by_surface(&self.outbound),
        })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

fn count_by_surface(occurrences: &[CanaryOccurrence]) -> serde_json::Value {
    let mut counts = serde_json::Map::new();
    for occurrence in occurrences {
        let entry = counts
            .entry(occurrence.surface.clone())
            .or_insert(serde_json::Value::from(0));
        let current = entry.as_u64().unwrap_or(0);
        *entry = serde_json::Value::from(current + 1);
    }
    serde_json::Value::Object(counts)
}

fn match_indices(haystack: &str, needle: &str) -> Vec<(usize, ())> {
    if needle.is_empty() {
        return Vec::new();
    }
    haystack
        .match_indices(needle)
        .map(|(i, _)| (i, ()))
        .collect()
}

/// A scripted stub response served for one replay turn. The body is a
/// template: `{{token:Kind}}` renders the placeholder the gateway minted
/// for `Kind` in the captured request; `{{half1:Kind}}` / `{{half2:Kind}}`
/// render the token split across two positions (exercise: a token divided
/// across stream events must survive the relay untouched).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScriptedResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// A recorded client session fixture (synthetic canaries only): the replay
/// harness sends each turn's request through the gateway, the stub answers
/// with the scripted response, and the canary report covers every seeded
/// occurrence. The standalone `provider-stub` binary reads the same file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionFixture {
    /// Which desktop client the session models, e.g. "claude-code".
    pub client: String,
    /// Wire protocol under test, e.g. "anthropic-messages".
    pub protocol: String,
    /// Gateway route the session replays against, e.g. "/v1/messages".
    pub route: String,
    #[serde(default)]
    pub canaries: Vec<CanarySpec>,
    pub turns: Vec<FixtureTurn>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FixtureTurn {
    pub name: String,
    /// Client headers sent through the gateway (protocol headers only; the
    /// agent credential here is a synthetic placeholder, never a real key).
    #[serde(default)]
    pub request_headers: std::collections::BTreeMap<String, String>,
    /// The client-side request body (contains the seeded canaries).
    pub request_body: serde_json::Value,
    /// The scripted provider response the stub serves for this turn.
    pub stub_response: ScriptedResponse,
    #[serde(default)]
    pub expect: FixtureExpect,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FixtureExpect {
    /// Terminal SSE event that must end the relayed response.
    #[serde(default)]
    pub terminal_event: Option<String>,
    /// Tool calls the response must carry (tool_use block / function_call).
    #[serde(default)]
    pub tool_calls_in_response: usize,
    /// The response must be a completed answer (text + terminal event).
    #[serde(default)]
    pub completed_answer: bool,
}

impl SessionFixture {
    /// Script map for [`stub_router`]: one scripted response per turn, in
    /// replay order, keyed by the provider path the gateway calls.
    #[must_use]
    pub fn stub_scripts(&self, provider_path: &str) -> HashMap<String, VecDeque<ScriptedResponse>> {
        let mut scripts: HashMap<String, VecDeque<ScriptedResponse>> = HashMap::new();
        for turn in &self.turns {
            scripts
                .entry(provider_path.to_string())
                .or_default()
                .push_back(turn.stub_response.clone());
        }
        scripts
    }
}

/// A loopback provider stub: records every request it receives and serves
/// the next scripted response for the request path (or a minimal completed
/// response when the script runs dry, so manual client runs never hang).
pub fn stub_router(
    capture: CaptureStore,
    scripts: HashMap<String, VecDeque<ScriptedResponse>>,
) -> Router {
    let scripts = Arc::new(Mutex::new(scripts));
    Router::new()
        .route(
            "/{*path}",
            axum::routing::any(stub_handler).with_state((capture, scripts)),
        )
        .fallback(stub_handler_fallback)
}

async fn stub_handler_fallback() -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Body::from("provider-stub: unscripted path"))
        .unwrap_or_else(|_| StatusCode::NOT_FOUND.into_response())
}

type StubState = (
    CaptureStore,
    Arc<Mutex<HashMap<String, VecDeque<ScriptedResponse>>>>,
);

async fn stub_handler(
    State((capture, scripts)): State<StubState>,
    request: Request<Body>,
) -> Response {
    let (parts, body) = request.into_parts();
    let body_bytes = to_bytes(body).await;
    let headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_ascii_lowercase(),
                value.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let header_value_hex = parts
        .headers
        .values()
        .map(|value| hex::encode(value.as_bytes()))
        .collect();
    let path = parts.uri.path().to_string();
    let method = parts.method.as_str().to_string();
    let uri = parts.uri.to_string();
    capture.record_with_header_bytes(&method, &uri, headers, header_value_hex, &body_bytes);

    let scripted = scripts
        .lock()
        .expect("script lock")
        .get_mut(&path)
        .and_then(VecDeque::pop_front);
    let scripted = scripted.unwrap_or_else(|| default_response(&path));
    let body_out = render_template(&scripted.body, &capture);
    let mut builder =
        Response::builder().status(StatusCode::from_u16(scripted.status).unwrap_or(StatusCode::OK));
    for (name, value) in &scripted.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    builder
        .body(Body::from(body_out))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn to_bytes(body: Body) -> Vec<u8> {
    use axum::body::to_bytes as axum_to_bytes;
    axum_to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default()
        .to_vec()
}

/// Minimal completed responses so an unscripted manual client run still
/// terminates cleanly (never a hang, never a fabricated provider error).
fn default_response(path: &str) -> ScriptedResponse {
    if path.contains("responses") {
        ScriptedResponse {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            body: concat!(
                "event: response.completed\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_stub\",\"status\":\"completed\",\"output\":[]}}\n\n"
            )
            .into(),
        }
    } else {
        ScriptedResponse {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            body: concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_stub\"}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            )
            .into(),
        }
    }
}

/// Find the placeholder the gateway minted for `kind` (legacy `<Email_0>`
/// or scoped `<tok:matter:nonce:Email_0>` shape) in the captured requests,
/// most recent first, so scripted responses echo the session's real token.
fn find_minted_token(capture: &CaptureStore, kind: &str) -> Option<String> {
    let captures = capture.snapshot();
    let pattern_suffix = format!("{kind}_");
    for captured in captures.iter().rev() {
        let mut rest: &str = &captured.body;
        while let Some(open) = rest.find('<') {
            let close = rest[open..].find('>')? + open;
            let candidate = &rest[open..=close];
            let tail_matches = candidate
                .trim_start_matches('<')
                .split(':')
                .next_back()
                .is_some_and(|tail| tail.starts_with(&pattern_suffix));
            if tail_matches {
                return Some(candidate.to_string());
            }
            rest = &rest[close + 1..];
        }
    }
    None
}

/// Render a scripted template against a capture store (public so the replay
/// harness can compute the expected response bytes and assert the gateway
/// relayed the stub body byte-exactly).
pub fn render_template(template: &str, capture: &CaptureStore) -> String {
    let kinds = collect_template_kinds(template);
    let mut out = template.to_string();
    for kind in kinds {
        let token = find_minted_token(capture, &kind).unwrap_or_else(|| format!("<{kind}_0>"));
        let char_len = token.chars().count();
        let split_at = char_len / 2;
        let half1: String = token.chars().take(split_at).collect();
        let half2: String = token.chars().skip(split_at).collect();
        out = out.replace(&format!("{{{{token:{kind}}}}}"), &token);
        out = out.replace(&format!("{{{{half1:{kind}}}}}"), &half1);
        out = out.replace(&format!("{{{{half2:{kind}}}}}"), &half2);
    }
    out
}

fn collect_template_kinds(template: &str) -> Vec<String> {
    let mut kinds = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        let Some(close) = rest[open..].find("}}") else {
            break;
        };
        let marker = &rest[open + 2..open + close];
        if let Some(kind) = marker
            .split_once(':')
            .filter(|(verb, _)| matches!(*verb, "token" | "half1" | "half2"))
            .map(|(_, kind)| kind)
        {
            if !kinds.iter().any(|k| k == kind) {
                kinds.push(kind.to_string());
            }
        }
        rest = &rest[open + close + 2..];
    }
    kinds
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canary(id: &str, value: &str) -> CanarySpec {
        CanarySpec {
            id: id.into(),
            value: value.into(),
            needles: vec![],
            seeded_in: vec!["prompt".into()],
        }
    }

    #[test]
    fn report_enumerates_occurrences_in_every_surface() {
        let canaries = vec![canary("email", "synthetic.canary@example.invalid")];
        let inbound = vec!["mail synthetic.canary@example.invalid now".to_string()];
        let captures = vec![
            CapturedRequest {
                seq: 1,
                method: "POST".into(),
                uri: "/v1/messages?trace=synthetic.canary@example.invalid".into(),
                headers: vec![
                    (
                        "x-canary-name".into(),
                        "synthetic.canary@example.invalid".into(),
                    ),
                    ("x-clean".into(), "clean".into()),
                ],
                header_value_hex: vec!["73796e7468657469632e63616e617279406578616d706c652e696e76616c6964".into(), "636c65616e".into()],
                body: "quote from synthetic.canary@example.invalid".into(),
                body_hex: "71756f74652066726f6d2073796e7468657469632e63616e617279406578616d706c652e696e76616c6964".into(),
                body_sha256: "0".into(),
                body_bytes: 43,
                captured_at_ms: 0,
            },
            CapturedRequest {
                seq: 2,
                method: "POST".into(),
                uri: "/v1/messages".into(),
                headers: vec![("x-clean".into(), "clean".into())],
                header_value_hex: vec!["636c65616e".into()],
                body: "clean body".into(),
                body_hex: "636c65616e20626f6479".into(),
                body_sha256: "0".into(),
                body_bytes: 10,
                captured_at_ms: 0,
            },
        ];
        let responses = vec![
            ObservedResponse {
                turn: 1,
                status: 200,
                body: "answer cites synthetic.canary@example.invalid".into(),
            },
            ObservedResponse {
                turn: 2,
                status: 400,
                body:
                    "{\"error\":\"refused with value mentioning synthetic.canary@example.invalid\"}"
                        .into(),
            },
        ];
        let report = CanaryReport::build(&canaries, &inbound, &captures, &responses);
        assert_eq!(report.inbound.len(), 1);
        assert_eq!(report.outbound.len(), 3, "url + header value + body");
        let surfaces: Vec<&str> = report.outbound.iter().map(|o| o.surface.as_str()).collect();
        assert!(surfaces.contains(&"outbound_url"));
        assert!(surfaces.contains(&"outbound_header_value"));
        assert!(surfaces.contains(&"outbound_body"));
        assert_eq!(report.responses.len(), 1);
        assert_eq!(report.errors.len(), 1);
        let summary = report.summary();
        assert_eq!(summary["outbound_occurrences"], 3);
        assert_eq!(summary["error_occurrences"], 1);
        // The JSON artifact is serializable and round-trips.
        let parsed: CanaryReport = serde_json::from_str(&report.to_json()).expect("report json");
        assert_eq!(parsed.outbound.len(), 3);
    }

    #[test]
    fn report_is_empty_when_capture_is_clean() {
        let canaries = vec![canary("email", "synthetic.canary@example.invalid")];
        let captures = vec![CapturedRequest {
            seq: 1,
            method: "POST".into(),
            uri: "/v1/messages".into(),
            headers: vec![("authorization".into(), "Bearer synthetic".into())],
            header_value_hex: vec!["4265617265722073796e746865746963".into()],
            body: "{\"text\":\"<Email_0>\"}".into(),
            body_hex: "7b2274657874223a223c456d61696c5f303e227d".into(),
            body_sha256: "0".into(),
            body_bytes: 20,
            captured_at_ms: 0,
        }];
        let report = CanaryReport::build(&canaries, &[], &captures, &[]);
        assert!(report.inbound.is_empty());
        assert!(report.outbound.is_empty());
        assert!(report.responses.is_empty());
        assert!(report.errors.is_empty());
    }

    #[test]
    fn template_renders_minted_token_and_halves() {
        let capture = CaptureStore::memory();
        capture.record(
            "POST",
            "/v1/messages",
            vec![],
            br#"{"text":"reach <Email_3> later"}"#,
        );
        let rendered = render_template(
            "delta one {{half1:Email}}|delta two {{half2:Email}} and {{token:Email}}",
            &capture,
        );
        assert_eq!(rendered, "delta one <Ema|delta two il_3> and <Email_3>");
    }

    #[test]
    fn template_falls_back_when_no_token_minted() {
        let capture = CaptureStore::memory();
        let rendered = render_template("value {{token:Phone}}", &capture);
        assert_eq!(rendered, "value <Phone_0>");
    }
}
