# Repository Guidelines

## Agent workflow

- Start from the user's requested behavior and inspect the relevant contract before editing. Keep changes in the owning crate and preserve the gateway → pipeline → vault boundary.
- For multi-step work that spans crates or changes security behavior, write a short execution plan using `PLANS.md`, then update it as findings change. Small, local edits need no plan file.
- Add focused tests for behavior changes. Before reporting completion, run the relevant focused tests, then `./scripts/agent-check.sh full` when the workspace is available. Report any check that could not run and why.
- Review the final diff for accidental secrets, raw documents, generated data, and unrelated changes. Do not commit or push unless the task calls for it.

## Code retrieval with XERJ

XERJ is the primary code search backend for this workspace. The `xerj` MCP server and automatic watcher should already be running; do not start a second watcher. Codex receives the server globally; OpenCode receives it from `opencode.jsonc`.

1. Read `~/.local/state/xerj/orca-sync-status.json` and select the `items[].prefix` whose `path` is this workspace. If absent, call `xerj_status`; if the workspace is still absent, run `python3 ~/.local/bin/xerj_orca_sync.py` once and retry.
2. Call `xerj_map` for that prefix once per session, then use `xerj_search` for a plain-language or symbol query, `xerj_def` for an exact symbol, or `xerj_code_search` for reference implementations. Request 3–5 hits and passages.
3. Use returned `file:line` locations. Open source files when a passage is insufficient or when editing. Use `rg` for config or docs outside the index, or after XERJ returns no useful result.

`XERJ_DISABLE_FEEDBACK=true` is set globally; do not send XERJ field reports or corpus reviews. RTK compresses shell output automatically; use normal commands and `rtk bypass` only when full output is needed.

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

## Agent skills

### Issue tracker

Use GitHub Issues in `jamon8888/hacienda-v2` for specs and tickets. See `docs/agents/issue-tracker.md`.

### Triage labels

Use the five default triage roles. See `docs/agents/triage-labels.md`.

### Domain docs

Use one root glossary and repository-wide ADRs. See `docs/agents/domain.md`.
