---
name: haven-change
description: Implement or debug behavior in Haven's Rust workspace, including the gateway, pipeline, vault, shared contracts, and review UI.
---

# Haven change workflow

Use the repository `AGENTS.md` for search, security, and verification rules.

1. Locate the behavior with XERJ and identify the owning crate. Keep shared types and configuration in `haven-common`; keep detection and tokenization in `haven-pipeline`, persistence and audit in `haven-vault`, and transport and UI in `haven-gateway`.
2. Trace the relevant data flow before changing a boundary. Sensitive source text must not be sent to upstream services, included in logs, or stored outside the vault by a new path.
3. Make the smallest coherent change and add a focused test at the appropriate layer. When a contract changes across crates, add an integration test in the affected crate's `tests/` directory.
4. Run the focused test, then `./scripts/agent-check.sh full` before completion when feasible. For UI changes, inspect the rendered page and include a screenshot in a pull request.
5. Summarize behavior, tests, and any remaining risk with file locations.

For live model tests, follow `README.md`; the default test suite intentionally skips tests requiring provisioned models.
