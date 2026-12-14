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
or content-block types and image/file payloads fail closed. The upstream
response remains streamed without parsing so SSE framing and opaque response
data pass through unchanged.

## Local evidence

- `cargo run -p haven-gateway /tmp/hacienda-smoke.toml` compiled the changed
  gateway and started it on loopback.
- `GET http://127.0.0.1:8090/v1/health` returned HTTP 200 with status `ok`.
- `git diff --check` completed without whitespace errors.

The local configuration points the OpenAI upstream to an unused loopback
port. No provider request was made. This evidence does not establish full
Responses protocol compatibility or prove egress blocking across all
content types; a local provider-stub exercise and focused tests remain needed
before treating HCV2-08 as complete.
