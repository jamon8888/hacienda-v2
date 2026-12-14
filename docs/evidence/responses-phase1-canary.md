# Responses Phase 1 canary evidence

Date: 2026-12-14

## Scope

This is a synthetic, local implementation slice for Codex Responses. It does
not use matter documents, real provider credentials, or live Codex Desktop
configuration.

The gateway accepts JSON Responses requests and tokenizes text in
`instructions`, string `input`, message content text, function-call arguments,
and function-call output. Model/tool identifiers and other opaque envelope
fields are left intact. The tripwire scans the resulting JSON and refuses a
request if detectable sensitive text remains in any field. Unknown input item
or content-block types and image/file payloads fail closed. Message shorthand
objects with `role` and `content` but no explicit `type` are accepted and
scanned. The upstream response remains streamed without parsing so SSE framing
and opaque response data pass through unchanged.

## Local evidence

- `cargo test -p haven-gateway --test responses` — 2 passed.
- The local provider stub replayed a three-request tool loop: function call,
  function result with a seeded email, and a follow-up turn. Function/item and
  response IDs, call/result pairing, opaque reasoning/metadata, SSE event order,
  terminal event, and continuation were preserved.
- The provider stub captured all three outbound request bodies. The seeded
  original `ada@example.invalid` was absent; the relevant prompt and tool
  result contained `<Email_0>`. An unknown future item was refused with HTTP
  403 and caused zero provider requests.
- `cargo run -p haven-gateway /tmp/hacienda-smoke.toml` compiled the changed
  gateway and started it on loopback.
- `GET http://127.0.0.1:8090/v1/health` returned HTTP 200 with status `ok`.
- `git diff --check` completed without whitespace errors.

The provider stub uses synthetic data and does not use real credentials,
matter documents, or live Codex Desktop configuration. This establishes the
tested text-only tool-loop slice; multimodal inputs remain fail-closed pending
file-specific review support.
