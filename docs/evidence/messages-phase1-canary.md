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

## Addendum 2026-12-15 — HCV2-07 test and hardening slice

The provider-stub replay and focused integration tests that the slice
above called for now exist, plus three small hardening changes found
while writing them:

- **Authentication presence check.** `/v1/messages` and
  `/v1/messages/count_tokens` refuse requests presenting no provider
  credential at all (missing or whitespace-only `x-api-key` and
  `authorization`) with 401 (`HavenError::Unauthorized`) before any
  parsing, tokenization, persistence or upstream call. The gateway
  holds no provider key, so this is presence-only: it never validates
  a credential and never substitutes one. The loopback bind remains
  the boundary for the proxy surface, as before.
- **Envelope validation.** A missing/blank/non-string `model` and an
  empty `messages` array now fail closed locally with the same
  value-free policy refusals as unknown blocks.
- **Header fidelity.** `x-stainless-*` client headers are forwarded on
  the Messages path (parity with Responses), and the upstream
  `request-id` response header is relayed on both streamed paths.
- **Field-order fidelity.** The workspace `serde_json` dependency now
  enables `preserve_order`, so the reserialized outbound envelope
  keeps the client's field order instead of sorting keys — this is
  what the existing "byte-semantic" claims require, and it makes the
  Responses replay test's captured-body comparison hold regardless of
  which crates are in the build.
- **Drive-by Responses fix.** The Responses walker now treats an input
  item with `role`/`content` but no `type` as a message (easy input
  messages may omit `type`). At the base commit this shape was refused
  as "untyped Responses input item", which failed the existing
  Responses replay test before any upstream call.

### Tests (`crates/haven-gateway/tests/messages.rs`, 8 tests)

Synthetic fixtures live in `crates/haven-gateway/tests/fixtures/messages/`
(`stream-request.json`, `stream-response.sse`, `message-response.json`,
`count-tokens-request.json`, `upstream-error.json`). A local provider
stub captures URI, headers and body; seeded canaries
(`ada@example.invalid`, spaced IBAN, a base64 image marker) are asserted
absent from the captured request, gateway errors and relayed responses.

- Streamed tool-use round trip: system/user/tool-result/tool-use-input
  tokenization, model/IDs/cache-control/thinking-signature/metadata
  preservation, protocol-header forwarding, SSE relayed byte-for-byte
  including a placeholder split across two `text_delta` events and the
  terminal `message_stop` event.
- Non-stream JSON relayed unrestored; `count_tokens` tokenized with the
  relayed count unchanged.
- Missing/blank credentials refused (401) before upstream; malformed
  JSON (400), unknown/image/document blocks, missing model/messages,
  empty messages, untyped or input-less blocks, and non-JSON content
  types refused (403) with zero captured provider requests and
  value-free errors.
- Tripwire refuses canaries hiding in walker-preserved fields
  (metadata, thinking text, tool name).
- Upstream 429 error status/body/`request-id` relayed unchanged.
- Incremental delivery proven against a gated stub that holds its
  second SSE chunk for 2.5 s: the first chunk reaches a real HTTP
  client before the stub finishes.

### Verification (pinned toolchain 1.100.1)

- `cargo test -p haven-gateway` — 24 passed (7 suites), including the
  8 new Messages tests and the previously failing Responses replay.
- `cargo test --workspace` — 78 passed (16 suites), 0 failed.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `rustfmt --edition 2021 --check` clean on the touched files
  (`proxy.rs`, `tests/messages.rs`, `error.rs`); `cargo fmt --all --
  --check` still reports pre-existing diffs in files this slice did
  not touch (present on the base branch), which were left alone to
  keep the diff scoped.

### Remaining

- No live Claude session replay against the real Anthropic endpoint
  was run (no provider credentials in this environment); the stub
  replay covers envelope/stream fidelity only.
- The wire-contract model where only the gateway holds the provider
  credential (wire spec behavior 5) is not implemented: the agent
  still presents its own credentials, which the gateway forwards.
- The tripwire remains rule-based until the lexicon lookup lands
  (HCV2-09/10), as noted in the original slice.