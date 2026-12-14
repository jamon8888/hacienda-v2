//! HAVEN gateway binary: binds the REST surface and the LLM proxy surface
//! on loopback and serves until one of them stops.

use tracing_subscriber::EnvFilter;

use haven_common::config::HavenConfig;
use haven_gateway::{assemble, proxy, routes};

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = match std::env::args().nth(1) {
        Some(path) => HavenConfig::load(std::path::Path::new(&path))?,
        None => {
            tracing::info!("no config path given; using defaults (workspace = cwd)");
            HavenConfig::default()
        }
    };
    let bind = config.server.bind.clone();
    let rest_port = config.server.rest_port;
    let proxy_port = config.server.proxy_port;

    let (state, _token) = assemble(config)?;

    let rest_app = routes::router(state.clone());
    let proxy_app = proxy::router(state);

    let rest_listener = tokio::net::TcpListener::bind((bind.as_str(), rest_port)).await?;
    let proxy_listener = tokio::net::TcpListener::bind((bind.as_str(), proxy_port)).await?;
    eprintln!("HAVEN REST/UI : http://{bind}:{rest_port}  (endpoints under /v1)");
    eprintln!("HAVEN proxy   : http://{bind}:{proxy_port}  (point ANTHROPIC_BASE_URL / Codex base_url here)");

    tokio::select! {
        res = axum::serve(rest_listener, rest_app) => res?,
        res = axum::serve(proxy_listener, proxy_app) => res?,
    }
    Ok(())
}
