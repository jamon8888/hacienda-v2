# Messages Phase 1 canary evidence

Date: 2026-12-14

## Scope

Synthetic, local implementation slice for the Anthropic Messages path
(HCV2-07). It does not use matter documents, real provider credentials, or
live Codex Desktop configuration.

`/v1/messages` and `/v1/messages/count_tokens` are now field-aware: only
documented content-bearing fields are tokenized (system text, user/assistant
message text, tool-result text, and string values inside tool-use input).
Model and tool identifiers, IDs, cache controls, thinking signatures and
encrypted reasoning blocks, metadata and other opaque values are preserved
byte-semantically. Malformed envelopes, unknown content-block types, and
image/file media are refused before any upstream call with value-free
errors. A final detector tripwire runs over the transformed request, and the
namespace, manifest and audit record are persisted before forwarding.
Protocol headers (`authorization`, `x-api-key`, `anthropic-version`,
`anthropic-beta`, `content-type`, `accept`) pass through unchanged, and the
upstream body is relayed as an unparsed byte stream, so streamed SSE events
keep their order and terminal event and tool-use arguments stay tokenized in
agent-visible responses. `/v1/chat/completions` keeps its previous generic
pass behavior unchanged.

## Local evidence

- `cargo build -p haven-gateway` — exit 0.
- `cargo clippy -p haven-gateway --all-targets -- -D warnings` — exit 0,
  no issues.
- `cargo fmt --all -- --check` — clean after `cargo fmt --all`.

The configured upstream points the Anthropic base URL at an unused loopback
port. No provider request was made. This evidence does not establish full
Messages protocol compatibility or prove egress blocking across all content
types; a local provider-stub replay and focused integration tests remain
before treating HCV2-07 as complete. No tests were added or run in this
slice. The tripwire is rule-based only (regex packs); the matter lexicon
lookup arrives with HCV2-09/10, so a known original is currently caught by
the detector rather than by lexicon identity.