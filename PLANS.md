# Integration plan — four upstream commits

Task: integrate four completed commits onto `jamon8888/hacienda-integrate`.

| # | Commit | Branch | Subject |
|---|--------|--------|---------|
| 1 | 11f63f39be1a4db5ce00a2eca5740158209d2221 | worker/hacienda-v2-codex-first | gateway: add streaming Responses proxy for Codex baseline |
| 2 | 590233dfa6c10f3b2a6e9f90a176792e8de5326f | jamon8888/placeholder-namespace | namespace: persist matter-scoped collision-safe placeholders |
| 3 | 190a8c9c2518f315b453a706481d05f466139d86 | jamon8888/word-roundtrip-spike | spikes: compare Word package patch with template regeneration |
| 4 | 7d3e49d330da8eab85ef84e31af23f64358564b0 | jamon8888/codex-desktop-policy-probe | probe: add Codex Desktop policy/confinement probe and evidence |

## Findings

- All four are single commits whose merge-base with HEAD (d5a1390) is HEAD itself.
- Only overlap: commits 1 and 2 both modify `crates/haven-gateway/src/proxy.rs`
  (+71 in commit 1 as a new streaming path, +24 in commit 2 for namespace plumbing).
  Commit 1 also touches `Cargo.toml`/`Cargo.lock`; commit 2 touches neither.
- Commits 3 and 4 add new files only (`spikes/`, `docs/evidence/`, `scripts/`) — no conflicts expected.

## Approach

Cherry-pick in order 1 → 2 → 3 → 4, resolving conflicts (expected in proxy.rs) by
keeping both changes: the Responses streaming path plus namespace plumbing.

## Verification

Ran on the integrated branch (HEAD 362b628):

- `cargo test --workspace` — exit 0; 15 suites, 69 passed, 0 failed, 0 ignored.
- `cargo clippy --workspace --all-targets -- -D warnings` — exit 0, no issues.

Commit the integration locally; do not push. Record conflict resolutions below.

## Conflict resolutions

Cherry-picks applied in order 1 → 2 → 3 → 4 with zero textual conflicts:

- Commit 1 (1088532) applied cleanly.
- Commit 2 (c330c22) auto-merged `crates/haven-gateway/src/proxy.rs`
  (commit 1 adds the streaming `responses` handler + `/v1/responses` route;
  commit 2 changes `pass` for `ns_store` persistence and reflows tests).
  Verified post-merge that both are present: route `post(responses)` at
  proxy.rs:38, `async fn responses` at proxy.rs:91, `ns_store.save(...orchestrator::lock(&st.pipeline.ns))`
  at proxy.rs:177. No semantic merge damage found.
- Commits 3 (dcdced4) and 4 (8417e28) add new files only.
## HCV2-07 Messages field-aware path (2026-12-14)

Replaced the generic recursive `pass` behind `/v1/messages` with a
field-aware path mirroring the accepted Responses slice: tokenize system
text, message text, tool-result text and tool-use input strings only;
refuse malformed envelopes, unknown content blocks and image/file media
before any upstream call with value-free errors; tripwire the transformed
request; persist namespace/manifest/audit before forwarding; relay the
upstream body as an unparsed stream (SSE order, terminal event and
tokenized tool-use arguments preserved). Added the shared
`/v1/messages/count_tokens` route. `/v1/chat/completions` keeps its
existing generic pass behavior; the shared tripwire error text was made
protocol-neutral. Evidence: `docs/evidence/messages-phase1-canary.md`.

## Verification

- `cargo build -p haven-gateway` — exit 0.
- `cargo clippy -p haven-gateway --all-targets -- -D warnings` — exit 0.
- `cargo fmt --all -- --check` — clean.
- Tests were not added or run in this slice (per task scope).
