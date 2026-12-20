//! Standalone loopback provider stub for session capture (HCV2-01).
//!
//! Records every request a client would send to a provider (URL, headers,
//! body) as NDJSON and answers with scripted SSE responses from a session
//! fixture, so a client run can be captured and replayed without ever
//! touching a real provider, live client configuration, or real credentials.
//!
//! Usage:
//!   provider-stub --port 8899 --capture /tmp/haven-capture.ndjson \
//!     [--fixture crates/haven-gateway/tests/fixtures/sessions/claude_messages_tool_session.json]
//!
//! The listener binds 127.0.0.1 only. Point a client at it by overriding the
//! provider base URL in the client's *process environment at launch* (e.g.
//! ANTHROPIC_BASE_URL / OPENAI_BASE_URL) - never by editing live client
//! configuration.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use haven_gateway::capture::{stub_router, CaptureStore, SessionFixture};

fn main() {
    let mut port: u16 = 8899;
    let mut capture_path: Option<PathBuf> = None;
    let mut fixture_path: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                port = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .expect("--port <u16>");
            }
            "--capture" => {
                capture_path = Some(PathBuf::from(args.next().expect("--capture <path>")));
            }
            "--fixture" => {
                fixture_path = Some(PathBuf::from(args.next().expect("--fixture <path>")));
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    let capture = match &capture_path {
        Some(path) => CaptureStore::with_ndjson_sink(path.clone()),
        None => CaptureStore::memory(),
    };

    let scripts = match &fixture_path {
        Some(path) => {
            let raw = std::fs::read_to_string(path).expect("read fixture");
            let fixture: SessionFixture =
                serde_json::from_str(&raw).expect("parse session fixture");
            // The fixture route is the full provider path (e.g.
            // "/v1/messages") a bare-origin base URL produces.
            fixture.stub_scripts(&fixture.route)
        }
        None => HashMap::new(),
    };

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(serve(port, capture, scripts));
}

async fn serve(
    port: u16,
    capture: CaptureStore,
    scripts: HashMap<String, VecDeque<haven_gateway::capture::ScriptedResponse>>,
) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("bind 127.0.0.1 (loopback only)");
    let address = listener.local_addr().expect("local address");
    println!("provider-stub listening on http://{address}");
    println!(
        "capture target: {}",
        if capture.has_sink() {
            "ndjson sink"
        } else {
            "memory only"
        }
    );
    axum::serve(listener, stub_router(capture, scripts))
        .await
        .expect("stub server");
}
