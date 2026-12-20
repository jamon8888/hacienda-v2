# HCV2-01 session capture and outbound canary baseline

Date: 2026-12-15 (re-verified 2026-12-20) · Issue: jamon8888/hacienda-v2#2 ·
Trace: SC1, R12–R15

## Scope and safety

Synthetic, local-only implementation slice for the Phase 0 capture/replay
harness. Everything here uses synthetic canaries and loopback stubs:

- no matter documents, no real provider credentials, no live client
  configuration is read or edited;
- no client traffic leaves the machine (the stub binds 127.0.0.1 only and
  the gateway is pointed at it by test config, not by touching any client);
- the synthetic agent credentials in fixtures
  (`synthetic-agent-key-not-a-real-credential`,
  `Bearer synthetic-not-a-real-token`) are placeholders, not secrets.

## Harness

- `crates/haven-gateway/src/capture.rs` — the capture library: the capture
  store (URL, method, ordered headers, body, SHA-256 per request), the
  canary report (`CanarySpec` → per-surface occurrences across
  inbound request bodies, outbound URL / header names / header values /
  bodies, client-visible responses, and the 4xx/5xx error path), and the
  scripted loopback provider stub (`stub_router`, template markers
  `{{token:Kind}}` / `{{half1:Kind}}` / `{{half2:Kind}}` so scripted
  responses echo the placeholder the gateway actually minted, optionally
  divided across two stream events).
- `crates/haven-gateway/src/bin/provider-stub.rs` — the same stub as a
  standalone binary for manual capture runs:
  `cargo run -p haven-gateway --bin provider-stub -- --port 8899 --capture /tmp/haven-capture.ndjson --fixture crates/haven-gateway/tests/fixtures/sessions/claude_messages_tool_session.json`
  (answers scripted SSE per turn, records every request as NDJSON,
  loopback bind only).
- `crates/haven-gateway/tests/fixtures/sessions/` — one recorded session
  per client, three turns each (prompt → tool roundtrip → follow-up):
  `claude_messages_tool_session.json` (Anthropic Messages wire) and
  `codex_responses_tool_session.json` (OpenAI Responses wire). Sessions
  seed four canary surfaces per the wire contract: prompt, entity inside
  a path, tool argument, tool result.
- `crates/haven-gateway/tests/sessions_replay.rs` — the replay harness.

## Verification (exact commands and results)

- `cargo test -p haven-gateway --test sessions_replay` — 5 passed
  (`claude_session_replays_with_tool_roundtrip_and_completed_answer`,
  `codex_session_replays_with_tool_roundtrip_and_completed_answer`,
  `stub_captures_url_headers_and_body_exactly`,
  `error_path_blocks_opaque_field_canary_before_any_outbound_call`,
  `error_path_blocks_unsupported_media_and_leaks_no_canary`), 1 ignored
  (the measurement below).
- Each replay asserts, per session and per turn: one outbound capture per
  turn with the exact provider URL and forwarded headers; a completed
  answer with terminal SSE event (`message_stop` /
  `response.completed`); at least one tool roundtrip (tool_use /
  function_call echoed and answered with tool_result /
  function_call_output); opaque fields preserved (model and tool
  identifiers, cache controls, reasoning, metadata, call ids);
  byte-exact relay of the provider response body; and the minted
  placeholder token divided across two stream events survives with client
  reassembly yielding the full token.
- `cargo test --workspace` — 78 passed, 0 failed (15 suites; the pre
  existing `responses_streams_tool_round_trip_and_follow_up_turn` now
  passes, see "Baseline protocol gaps" #1).
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo fmt --all -- --check` — clean on every file this slice adds or
  edits; it still reports pre-existing unformatted files committed at the
  base branch before this work (16 files across haven-pipeline,
  haven-vault and haven-gateway: detector.rs, facts.rs, gliner.rs,
  gliner_onnx.rs, legal.rs, qwen.rs, reindexer.rs, store.rs, xberg.rs,
  xerj.rs, gliner_e2e.rs, audit.rs, crypto.rs, manifest.rs, routes.rs,
  api.rs). They are left untouched to keep this PR scoped; they deserve
  one dedicated mechanical fmt commit.
- `cargo check --workspace` — clean.
- Re-verified 2026-12-20 on the committed tree: `cargo check -p
  haven-gateway --all-targets` clean; focused suites green (sessions_replay
  5 passed + 1 ignored measurement, responses 1 passed).

## Branch-base state (recorded 2026-12-20)

This branch is based on `feat/hacienda-v2-codex-first` at `ff1b569` (the
tip at dispatch time) and was verified there. The base branch tip has
since advanced to `d064587` (lexicon types, issue #10), which does not
compile, so the suite cannot run on that merge state:

- `crates/haven-pipeline/src/orchestrator.rs:85` and `:166` — syntax
  error: "expected expression, found keyword `ref`";
- `crates/haven-pipeline/src/tokenizer.rs:63` — E0596: `lexicon.0`
  borrowed as mutable without `mut`;
- plus an unused-import warning at `tokenizer.rs:20`.

The errors are in files this PR never touches; fixing them here would
mix another work item's repair into this PR. The base needs its own
one-line-per-site repair before any branch rebased onto it can verify.

## Canary report (harness output, this machine)

Both reports are written to `$TMPDIR/hcv2-01-canary-report-<protocol>.json`
on every replay run:

| Session | Canaries | Inbound occurrences | Outbound (URL+headers+body) | Response occurrences | Error path |
| --- | --- | --- | --- | --- | --- |
| claude-messages | 4 | 8 (all 4 ids) | **0** | 2 (provider-emitted) | **0** |
| codex-responses | 4 | 6 (all 4 ids) | **0** | 8 (provider-emitted) | **0** |

Every seeded canary (email in prompt, IBAN inside a path, phone in a tool
argument, DOB in a tool result) is enumerated inbound and appears nowhere
in the outbound URL, header names, header values, or bodies, and never in
a refusal message. Response occurrences are exactly the ones the scripted
provider itself emitted in its tool call (the gateway relays provider
bytes untouched by design; with a real provider those arguments derive
from tokenized input). Canaries planted in opaque fields and in refused
image media both block before any provider call with value-free errors
(403, zero outbound captures).

## Baseline protocol gaps (measured on the current baseline)

1. **Responses EasyInputMessage refused (found and fixed in this slice).**
   The field-aware Responses walker rejected bare `{role, content}` input
   items without a `type` discriminator — the shape real Codex clients
   send for plain turns. It broke the repo's own streaming test (403 on
   turn 1) and any replayed Codex session. Fixed: role-keyed items are now
   tokenized with the same content rules as typed messages (media and
   unknown blocks still fail closed).
2. **Rules-only detection limits the canary set.** Person, org and
   location names are not detected by the rule packs, so an entity in a
   path is only exercised with a rule-detectable value (IBAN inside a
   path). Name-in-path canaries stay untokenized until the neural layer
   (HCV2-14/15) — recorded as the recall gap, not as egress safety.
3. **Client header allowlist.** Only the documented protocol headers are
   forwarded (`x-client-debug-note` is dropped in the capture tests).
   Future client protocol headers will be lost until allowlisted; the
   capture makes this observable per run.
4. **Image/file blocks refuse.** Codex image/file content and Claude
   image/document blocks fail closed, so real sessions using them cannot
   complete through the gateway yet (needs the decoder + steward policy).
5. **No lexicon-identity tripwire yet.** The tripwire is rule-based only;
   a known vault original is caught by detection, not by lexicon identity
   (arrives with HCV2-09/10).
6. **Chat Completions remains a generic pass** (tokenize-all /
   restore-all), inconsistent with the field-aware Messages and Responses
   paths; optional per the wire contract exclusions.
7. **Requests are buffered, responses stream.** The gateway reads the
   whole request body before transforming; response bodies relay as an
   unparsed byte stream. Fine for agent-session sizes, worth a budget
   note for very large uploads.
8. **count_tokens shares the Messages envelope rules** (same
   tokenization, same refusals); no GET-shaped variants are supported.

## Reference-machine measurements

Machine: Intel Core i7-3520M @ 2.90 GHz, 16 GiB RAM, macOS (darwin) — the
representative 16 GiB workstation class from the delivery plan. Measured
by `measure_reference_session_latency` (ignored test; 3 warmup + 20
measured iterations, fresh stub + gateway assembly per iteration, full
3-turn session replay each):

| Session | min | median | mean | p95 | total (20 iters) |
| --- | --- | --- | --- | --- | --- |
| claude-messages (3 turns, 1 tool roundtrip) | 38 ms | 42 ms | 42 ms | 46 ms | 847 ms |
| codex-responses (3 turns, 1 tool roundtrip) | 40 ms | 44 ms | 44 ms | 51 ms | 886 ms |

Re-run 2026-12-20 on the same machine while several concurrent agent
builds were running (contention, not comparable to the reference run):
claude-messages min 130 / median 274 / mean 275 / p95 487 ms;
codex-responses min 91 / median 252 / mean 265 / p95 428 ms. The 12-15
quiet-machine numbers above are the reference values.

These are harness wall-clock costs (assembly + replay + capture), not a
latency budget; Phase 0 numbers for the wire budget start here.

## Remaining gate for real client sessions

A recorded session from the real Claude and Codex desktop clients is the
one acceptance item this slice cannot honestly claim. What exists now:
the stub records every outbound request as NDJSON and serves scripted
SSE, and fixtures replay deterministically. What remains: launch each
desktop client against the stub **without editing live client
configuration** — e.g. start it in a sandboxed profile with the provider
base URL overridden in the process environment
(`ANTHROPIC_BASE_URL=http://127.0.0.1:8899`,
`OPENAI_BASE_URL=http://127.0.0.1:8899/v1`) — drive one scripted
tool-call task per client, then compile the NDJSON capture into a session
fixture and replay it through the gateway exactly as the synthetic
fixtures are replayed today. That step needs a human-run desktop session
and is the exact remaining gate for HCV2-01 acceptance.
