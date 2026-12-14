# Repository Guidelines

## Project Structure & Module Organization

This is a Rust workspace with four crates under `crates/`: `haven-common` holds shared models and configuration, `haven-vault` stores manifests and audit records, `haven-pipeline` detects and tokenizes sensitive data, and `haven-gateway` serves the REST API, proxy, and review UI. Rust sources live in each crate's `src/`. Integration tests are in `crates/haven-gateway/tests/` and `crates/haven-pipeline/tests/`; pipeline test fixtures are in `crates/haven-pipeline/tests/fixtures/`. The gateway's self-contained UI is `crates/haven-gateway/assets/ui.html`. See `launch/` for local model and agent startup scripts.

## Build, Test, and Development Commands

- `cargo build --workspace` builds all crates with the pinned Rust toolchain in `rust-toolchain.toml`.
- `cargo test --workspace` runs the standard unit and integration suite.
- `cargo fmt --all -- --check` checks Rust formatting; run `cargo fmt --all` to apply it.
- `cargo clippy --workspace --all-targets -- -D warnings` checks lint warnings across targets.
- `cargo run -p haven-gateway path/to/haven.toml` starts the local gateway; see the minimal configuration in `README.md`.
- `./launch/qwen-serve.sh` starts the local embeddings reader needed for default search behavior. See `launch/README.md` before using the optional model services and agent wrappers.

## Coding Style & Naming Conventions

Follow Rust 2021 conventions and `rustfmt` defaults (four-space indentation). Use `snake_case` for modules, functions, and files; `UpperCamelCase` for types; and `SCREAMING_SNAKE_CASE` for constants. Keep shared contracts in `haven-common` and avoid bypassing the pipeline or vault from gateway routes. Workspace Clippy configuration denies `unwrap_used`; return or handle errors explicitly.

## Testing Guidelines

Add focused unit tests beside changed modules and cross-crate behavior tests under the relevant crate's `tests/` directory. Name integration test files by behavior, as in `roundtrip.rs` and `api.rs`. Run `cargo test --workspace` before submitting. Live GLiNER tests require provisioned models and are ignored by default; the exact opt-in command is in `README.md`. No coverage threshold is configured.

## Commit & Pull Request Guidelines

Use concise imperative commit subjects that name the affected area, such as `pipeline: reject overlapping spans`. In pull requests, describe the behavior change, configuration or feature flags, and test commands run; link the relevant issue. Include screenshots when changing `assets/ui.html`.

## Security & Configuration

Keep the gateway bound to loopback unless network exposure is intentional. Set `HAVEN_PASSPHRASE` for encrypted vault storage. Do not commit credentials, raw sensitive documents, downloaded models, or generated `.haven/` data.
