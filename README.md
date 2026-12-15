# HAVEN — M1 + M2 (local Qwen search reader)

This repository is the starting prototype for **Hacienda v2**. The new
[implementation spec](docs/specs/hacienda-v2.md) and
[delivery plan](docs/plans/hacienda-v2-roadmap.md) describe the target; the
status below describes the existing prototype and does not establish the v2
security guarantees.

The current implementation is a local-first gateway intended to let coding
agents work on regulated folders. Milestone status: **M1 complete** (pipeline core, vault, gateway),
**M2 well advanced**: `/v1/search` + loopback guard + launch wrappers — with a
**registered PRD deviation**: the search reader is a **local Qwen GGUF
embedding index** (replaces the xerj sidecar, which stays available as
`backend = "sidecar"`). Remaining engine adapters are stubbed behind traits
(see "Integration seams").

## Status (what actually works today)

- **Tokenization contract** — rules-based detection (email, phone, ISO DOB,
  IBAN with mod-97 checksum), overlap resolution (longest span wins,
  `Manual` shadows automatic, format-specific beats generic), per-session
  per-kind placeholders (`<Email_0>`, `<Name_3>`), manifest entries with
  byte offsets and recognizer provenance.
- **Restore contract (gaze semantics)** — only issued placeholders restore;
  unknown placeholders are refused with `409` and never guessed.
- **Vault** — versioned manifests (v1, v2, ...) encrypted at rest with
  XChaCha20-Poly1305 when `HAVEN_PASSPHRASE` is set (plaintext dev mode is
  loudly marked otherwise); append-only, hash-chained audit log with
  tamper detection on every open.
- **Gateway** (axum, single binary, loopback-only):
  - REST `:8090` — `/v1/health`, `/v1/scan`, `/v1/documents`,
    `/v1/documents/{id}/clean`, `/v1/documents/{id}/review` (UI source
    view + manifest offsets, never originals), `/v1/annotations` (manual
    PII → re-tokenize → manifest v(n+1) → delta reindex), `/v1/restore`
    (policy-gated per surface: agent vs UI), `/v1/audit`.
  - Proxy `:8787` — OpenAI- and Anthropic-compatible shapes; tokenizes
    every string in the request body, forwards to the configured upstream,
    restores every string in the response; audited. Without an upstream
    configured it answers `503` (fail closed).
- **Delta reindex to the search reader (M2)** — after ingest or annotation,
  the clean (pseudonymized) text of only the affected documents is embedded
  and indexed by a background worker; nothing raw ever reaches the index.
- **Local Qwen GGUF search reader (M2, default)** — clean text is embedded
  through an OpenAI-compatible `/v1/embeddings` endpoint (`llama-server`
  running the Qwen3-Embedding GGUF, see `launch/qwen-serve.sh`) and stored
  as normalized vectors in an in-process cosine index persisted under
  `<workspace>/.haven/index/` (`QIDX1` meta.json + f32 vectors.bin).
- **`POST /v1/search` (M2)** — embeds the query (stays local; the audit
  stores only its length), ranks by cosine similarity, returns hits with
  placeholder-bearing snippets — this route can never leak originals. Two
  full readers ship: the local Qwen index (default, ADR-9) and the REAL
  xerj engine behind `backend = "sidecar"` — ES-compatible API, article-
  aware passages embedded by the same Qwen endpoint, and ONE hybrid
  request fusing BM25 + kNN with RRF (the recommended reader for legal
  corpora: exact references via BM25, semantic recall via kNN). The
  Query-1/Reader-1 model bundles and `rerank` (egress) stay out of scope
  per PRD 5.4. `backend = "none"` disables search (fail closed, 503).
- **`POST /v1/ask` + `GET /v1/facts` (ADR-10)** — the Query-1 CONTRACT
  (xerj.org/blog/xerj-query-ai-model) re-implemented HAVEN-side, still
  zero-fork: ingest cuts one text fact per article-aware passage of the
  CLEAN text into a JSONL ledger (`<workspace>/.haven/facts/`), `/v1/ask`
  retrieves the top-k facts through the configured reader, numbers them
  `[F1]..[Fn]` exactly like the blog's record listing, and a local Qwen
  GGUF chat endpoint (`launch/qwen-chat.sh`) answers ONLY from them or
  abstains. Every degenerate case (no reader configured, endpoint down,
  empty retrieval, model abstention) returns the `UNKNOWN` status of the
  Query-1 envelope — the ask path never fabricates, never egresses and
  audits only the question length; the proprietary `--facts-model-dir`
  bundle (674 MiB RSS just for model state) stays unprovisioned.
- **Extraction engine: the REAL xberg (M2)** — the seam is now wired to
  the real engine: crate `xberg` 1.5.x (github.com/xberg-io/xberg, MIT,
  pure Rust, successor of kreuzberg), compiled in behind the `xberg`
  cargo feature with the pdf/office/excel/email/html/xml format packs —
  native-first PDF text layer, NO C/pdfium dependency, OCR backends
  compiled out in v1 (scanned-image OCR is M3; `disable_ocr` is set
  explicitly). Build `--features xberg` and set
  `[extraction] engine = "xberg"`: PDF/DOCX/XLSX/... extract as Markdown
  through the same ingest path (adapter tests run real fixtures); without
  the feature the config still refuses to assemble loudly. The crate is
  pinned exactly (`=1.5.5`) — upgrades are deliberate, reviewed against
  the adapter tests.
- **Neural detection backend (M2)** — the real GLiNER backend ships behind
  the `gliner` cargo feature: `OnnxGliner` runs an in-process ONNX Runtime
  session (load-dynamic via `ORT_DYLIB_PATH`) over the FP32
  gliner_multi_pii-v1 checkpoint (~1.1 GiB), feeding the `SpanSource`
  contract; `engine = "gliner"` assembles the rules ∪ neural ensemble
  (`EnsembleDetector`, longest-span-wins via the resolver). The input
  recipe was reverse-engineered from the official GLiNER processor and
  validated end to end: FR/EN live-model E2E tests plus the Python oracle
  (`scripts/probe_gliner_run.py`) that established the ground truth.
  PRD deviation (registered): the checkpoint is gliner_multi_pii-v1
  (PII-trained, multilingual) rather than GLiNER 2.5 - the seam is
  version-agnostic, so upgrading is a `model_path` swap. `engine =
  "rules"` (default) keeps the near-zero-false-positive behavior.
- **Review UI (M2)** — the human review surface ships: a single
  self-contained HTML shell (`haven-gateway/assets/ui.html`, inline
  CSS/JS, no CDN, no build step) embedded into the binary and served at
  `/ui` (auth-exempt like health; every API call needs the bearer). It
  drives the real flow end to end: document list + rescan, source pane
  with span highlights (from `/review`), selection → manual annotation →
  re-tokenization + reindex, clean view, surface-gated restore test,
  search and the audit tail. The Tiptap/ProseMirror editor swap is M3
  polish — the selection → annotation contract is what matters.
- **Loopback guard (M2)** — the gateway refuses non-loopback binds unless
  `[server] expose_network = true` is set explicitly (PRD chapter 8).
- **Launch wrappers (M2)** — `launch/haven-claude.sh` and
  `launch/haven-codex.sh` build/start the gateway and point the agent CLIs
  at the proxy; `launch/qwen-serve.sh` serves the embeddings model and
  `launch/qwen-chat.sh` the answer reader (see `launch/README.md`).

## CI

GitHub CI runs formatting, Clippy, and workspace tests on Linux; workspace
tests on macOS Apple Silicon, macOS Intel, and Windows; optional-feature tests
and a release-profile gateway build on Linux; and a RustSec audit. It also
builds an unsigned universal macOS gateway with both `arm64` and `x86_64`
slices, uploaded with a SHA-256 checksum. Pull requests receive a dependency
review. The audit runs weekly, and Dependabot opens weekly Rust and GitHub
Actions update PRs. All Cargo checks use `Cargo.lock`; live GLiNER tests
remain opt-in because they require a provisioned model and ONNX runtime.
Require `Format, Clippy, tests (Linux)`, `Tests (macos-15)`,
`Tests (macos-15-intel)`, `Tests (windows-latest)`,
`Optional features and release build`, `macOS release slice (arm64)`,
`macOS release slice (x86_64)`, `macOS universal release build`,
`RustSec audit`, and `Dependency review` in the `main` branch protection
rules to enforce the pipeline before merge.

## Quickstart

```sh
cargo test --workspace          # 47 tests, including a 512-case round-trip property test
cargo run -p haven-gateway path/to/haven.toml
# then open the review UI (paste the one-time REST token):
#   http://127.0.0.1:8090/ui
# one-time: serve the Qwen embeddings model for the search reader
./launch/qwen-serve.sh
# optional: serve the local ANSWER reader for /v1/ask (ADR-10)
./launch/qwen-chat.sh
# one-time: provision the GLiNER model + onnxruntime for the neural engine
./launch/gliner-model.sh ./models
# one-time: install the pinned xerj sidecar (sha256-verified release, no fork)
./launch/xerj-provision.sh
# live-model E2E (after provisioning; --test-threads=1 keeps one session):
#   ORT_DYLIB_PATH=./models/onnxruntime/onnxruntime-linux-x64-1.31.0/lib/libonnxruntime.so \
#   HAVEN_GLINER_MODEL=./models/gliner \
#   cargo test -p haven-pipeline --features gliner -- --ignored --test-threads=1
# or, in one command with the agent CLI:
./launch/haven-claude.sh ./haven.toml
```

Minimal `haven.toml`:

```toml
[server]
bind = "127.0.0.1"
rest_port = 8090
proxy_port = 8787
token = "change-me"

[workspace]
root = "~/clients/acme-corp"

[policy]
agent_restore = "deny"   # full | redacted | deny
ui_restore  = "full"

[upstream]
anthropic_base_url = "https://api.anthropic.com"
openai_base_url    = "https://api.openai.com/v1"

[search]
backend = "local"                              # local | sidecar | none
embeddings_url = "http://127.0.0.1:8734"       # llama-server (qwen-serve.sh)
# answers_url = "http://127.0.0.1:8735"        # answer reader for /v1/ask (qwen-chat.sh, ADR-10)
# query_prefix = "Instruct: find client documents\nQuery: "  # Qwen3-Embedding tip
# --- legal-corpus hybrid mode (recommended for juridique) ---
# backend = "sidecar"                            # real xerj engine
# base_url = "http://127.0.0.1:9200"             # ./launch/xerj-serve.sh
# index_name = "haven_clean"                     # xerj index for clean passages
# passage_chars = 1200                           # article-aware chunking budget

[extraction]
engine = "text"                                # text | xberg (real engine, build with --features xberg)

[detection]
engine = "rules"                               # rules | gliner (feature `gliner` + model)
# threshold = 0.5                              # neural confidence floor
# model_path = "./models/gliner"               # model.onnx + tokenizer.json + gliner_config.json
```

Then point the agents at the proxy:

```sh
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787   # Claude Code (+ beta allowlist flags, see PRD ch. 11)
# Codex: set the OpenAI-compatible base_url to http://127.0.0.1:8787/v1
```

`smoke.sh` runs the full HTTP story against a demo folder (health, 401
without token, scan, clean view, agent-restore denial, UI restore, audit
trail, fail-closed proxy, on-disk encrypted manifest, local-index search
against a mock embeddings endpoint).

## Layout (PRD chapter 13)

| Crate | Contains |
|---|---|
| `haven-common` | EntityKind / Detection / Recognizer, per-session placeholder namespace, haven.toml model, shared error type |
| `haven-vault` | ManifestStore (versioned, AEAD-encrypted), AuditLog (hash-chained JSONL), ciphers |
| `haven-pipeline` | Detector trait + rule packs + `EnsembleDetector` fusion, `gliner.rs` neural contract (`SpanSource`/`GlinerDetector`), resolver, tokenizer/restorer, DocumentStore + `Extractor` seam (`TextExtractor`), Pipeline orchestrator, Reindexer seam + `QwenIndex` (local GGUF reader) + `XerjClient` (legacy sidecar) + `FactStore` (Query-1 ledger, ADR-10) |
| `haven-gateway` | axum routers for REST + proxy, bearer auth middleware, policy gates, assembly (`assemble()`), review UI shell (`assets/ui.html` served at `/ui`), thin `main.rs` |

Workspace discipline: `clippy::unwrap_used = deny` (poison-tolerant mutex
helper instead), engines pinned in `[workspace.dependencies]`, release
profile `lto=thin / codegen-units=1 / strip=symbols`, MSRV pinned via
`rust-toolchain.toml`.

## Integration seams (next milestones)

| PRD component | Seam to implement | Where |
|---|---|---|
| xberg 1.5.x (112 formats, native-first PDF + per-page OCR) | **real engine shipped** — crate `xberg` 1.5.5 (github.com/xberg-io/xberg, MIT, pure Rust, successor of kreuzberg) behind the `xberg` feature + `engine = "xberg"`; pdf/office/excel/email/html/xml packs, native-first PDF text layer (no C/pdfium), content as Markdown; OCR backends compiled out in v1 (M3). The in-tree `TextExtractor` stays the default engine | `haven-pipeline/src/xberg.rs`, `haven-pipeline/src/store.rs` |
| anno + GLiNER 2.5 (ONNX int8, ~1 GiB FP32 checkpoint) | **backend shipped** — `OnnxGliner` (in-process ONNX Runtime, FP32 gliner_multi_pii-v1) behind the `gliner` feature + `EnsembleDetector` fusion; PRD deviation: PII-trained v1 checkpoint instead of GLiNER 2.5, upgrade = `model_path` swap | `haven-pipeline/src/gliner_onnx.rs`, `haven-pipeline/src/gliner.rs` |
| gaze-pii (verified bundles, Nym second pass, policy file) | replaces/extends `RulePacks` + resolver; keep restore semantics | `haven-pipeline`, `haven-vault` |
| xerj sidecar (PRD ch. 5.4, ADR-9 keeps it selectable) | **real backend shipped** — `XerjClient` rides the actual engine's ES-compatible API: article-aware passage ingest (`legal.rs` chunker + Qwen embeddings + cosine dense_vector mapping) and hybrid BM25 + kNN + RRF queries. The Query-1 fact/ask CONTRACT is re-implemented HAVEN-side (`facts.rs` ledger + `/v1/facts` + `/v1/ask`, fail-closed UNKNOWN, local Qwen GGUF chat reader — ADR-10); the proprietary Query-1/Reader-1 bundles and `rerank` stay out (bundle/egress). `backend = "local"` (ADR-9) remains the default reader | `haven-pipeline/src/xerj.rs`, `haven-pipeline/src/legal.rs`, `haven-pipeline/src/qwen.rs`, `haven-pipeline/src/facts.rs` |
| Tiptap review UI | **seam shipped** — static shell served at `/ui` (selection → annotation → restore contract live); the Tiptap/ProseMirror editor swap is M3 polish | `haven-gateway/assets/ui.html`, `haven-gateway/src/routes.rs` |

## Upgrading xerj without forking

HAVEN never patches, forks or vendors the xerj source. The engine is
consumed as a release artifact through its documented surfaces only:

- **Pinned provisioning** — `./launch/xerj-provision.sh` downloads one
  exact release (default `v1.0.0-rc.106`, override with `XERJ_VERSION`),
  verifies it against the SHA256 file the xerj repo publishes alongside
  each asset, and installs the binary into `./bin/xerj`. The **musl**
  build is the default (static, no glibc floor — runs on any host);
  `XERJ_LIBC=gnu` selects the dynamically linked one.
- **Client-side logic** — everything HAVEN cares about lives outside the
  engine: article-aware passage chunking (`legal.rs`), Qwen embeddings
  (`qwen.rs`), index mapping and the hybrid BM25 + kNN + RRF query shape
  (`xerj.rs`). A new xerj release cannot silently change HAVEN's behavior.
- **Contract probe at startup** — `./launch/xerj-serve.sh` replays the
  exact requests the pipeline makes (index mappings, `_doc/{id}__p{n}`
  passage indexing, hybrid `_search`) against a throwaway index and fails
  loudly if a release breaks the shape (it also refuses to attach to a
  stale node already holding port 9200, and detects a node that died at
  bind time). A probe failure says exactly what to do: pin the previous
  release and compare.
- **Upgrade procedure** — bump the pin, restart, let the probe decide:
  ```sh
  XERJ_VERSION=v1.0.0-rc.NNN ./launch/xerj-provision.sh
  ./launch/xerj-serve.sh            # CONTRACT PROBE: OK = upgrade safe
  ```
  Deliberate version jumps reviewed by a probe, never silent semver drift.
- **Optional bundles stay out** — the engine's fact/ask path (`/_facts` +
  `--facts-model-dir`, proprietary Query-1 model) and the `rerank` egress
  feature are not provisioned. HAVEN implements the fact contract itself
  (ADR-10: local ledger + `/v1/ask` answered by the local Qwen GGUF chat
  reader), so an engine upgrade never drags a model bundle in. The
  readiness probe stays the ES-compat root endpoint (`GET /`), and the
  gateway still enforces loopback-only binds.

## Known limitations (deliberate M1 scope, all tracked in the PRD)

1. **Text formats by default; binary formats behind the xberg feature** —
   the default `TextExtractor` still covers md/txt/csv/json/toml/yaml/
   log/eml only. Build `--features xberg` (real engine, pinned `=1.5.5`)
   to add PDF (native text layer), DOCX/PPTX/ODT/PPT, XLSX, EML/MSG,
   HTML/XML. Scanned-image OCR (per-page OCR backends) remains M3.
2. **Neural recall, tuned narrow** — the GLiNER ONNX backend works end to
   end (feature `gliner` + provisioned model) but the label set stays at
   the checkpoint's core PII vocabulary (labels compete through the
   shared prompt) and long texts chunk without overlap, so spans never
   cross chunk boundaries. The manual-annotation endpoint remains the
   designed relief valve and drives re-tokenization + reindex.
3. **KDF stand-in** — manifest keys derive from `SHA-256(passphrase ‖ salt)`;
   argon2id + OS-keychain wrapping is roadmap M4. The on-disk format
   (`HVEN1` + nonce + AEAD ciphertext) already supports re-wrapping.
4. **Naive placeholder replace** — if a source document literally contains
   `<Name_0>`, restore cannot distinguish it from a minted token. M2
   hardens with session-scoped delimited token formats (risk register).
5. **Single session namespace** (`default` for documents, `proxy` for
   proxied requests) — multi-session UI/agent isolation is M2/M3 work.
6. **Proxy forwards provider credentials** and does not require the HAVEN
   token; the loopback bind is enforced at startup (`expose_network` opt-in
   required for anything wider). OS-level egress allowlisting for the
   agent processes remains M2/M3 work.

## Tests

```sh
cargo test --workspace
```

- round-trip property (proptest, 512 cases): tokenize → restore identity
- per-kind placeholder consistency across repeated originals
- IBAN mod-97 acceptance/rejection incl. spaced and contiguous forms
- manual-annotation shadowing, DOB-over-phone specificity
- audit append/verify + tamper detection
- vault crypto round-trip + wrong-passphrase failure + plaintext marker
- xberg adapter (`--features xberg`): real PDF/DOCX/XLSX fixtures extract
  through the engine (native-first text layer), unsupported extensions
  error instead of guessing, the engine-aware scan picks up binary formats
- legal passage chunking: article boundaries, structural anchors
  (TITRE › DISPOSITIONS › Chapitre › Article), sentence fallback, oversized
  articles split under the budget
- xerj sidecar contract (mock ES-compat server): passage ingest carries
  the cosine vector + source_id, index mapping ensured once, hybrid query
  fuses match + knn with RRF and the query embedding is local, fail-closed
  without a sidecar
- manifest save/load under encryption, unknown-placeholder refusal,
  version discovery
- full HTTP flow: health → 401 → scan → clean → annotate (v2) →
  restore refusal (409) → restore (200) → audit tail
- extraction seam: a fake second engine swaps `read_raw` without touching
  ingest; default store keeps the text engine and its format gate;
  `engine = "xberg"` refuses to assemble
- search readers: local Qwen index against a mock embeddings endpoint
  (scan embeds clean text, `/v1/search` ranks and returns placeholder-only
  snippets, index persists under `.haven/index/`); legacy xerj sidecar
  against a mock sidecar; audit never stores query content; startup
  refuses non-loopback binds without opt-in
- fact ledger + ask (ADR-10): ledger replace-on-reingest is idempotent and
  persists; `/v1/ask` fails CLOSED without a reader (UNKNOWN envelope,
  never an error page); the full ANSWER path proves via a captured reader
  prompt that only numbered clean facts + the question reach the model,
  and evidence carries fact ids and placeholder-only text
- proxy JSON walk: nested content blocks tokenized and restored

## Coding agents

Start Codex from the repository root so it loads `AGENTS.md` and the project
`.codex/config.toml` from a trusted checkout. The repository skill
`$haven-change` is available for Rust and gateway UI changes. XERJ is already
configured globally for source search; the project config adds OpenAI's
read-only documentation MCP server for Codex and OpenAI integration questions.

OpenCode uses the same `AGENTS.md` and `.agents/skills/haven-change/SKILL.md`.
Its project `opencode.jsonc` connects to the local XERJ node and the same
read-only documentation server. Start either agent from this repository root.
The project also includes 27 maintained engineering and productivity skills
from mattpocock/skills; see `THIRD_PARTY.md` for the pinned source and license.

Run `./scripts/agent-check.sh quick` for formatting and a workspace check, or
`./scripts/agent-check.sh full` for formatting, Clippy, and the standard tests.
`PLANS.md` is a short template for work that spans crates or security
boundaries. Start a new Codex session after changing agent guidance or skills
so their discovery metadata is refreshed.

## Bench (measured, not estimated)

- **Ask path, real weights** — `scripts/e2e_ask.sh` runs the whole story
  against REAL GGUF weights through llama-server (Qwen3-Embedding 0.6B +
  Qwen3-0.6B chat, `/no_think` + `<think>`-strip): search ranks the right
  document with placeholder-only snippets; `/v1/ask` answers IN FRENCH
  grounded in the clean facts with a `[F1]` citation, abstains (`UNKNOWN`)
  on a question outside the corpus, fails closed without `answers_url`;
  the ledger never carries originals; the audit stores only the question
  length. 15/15 checks. (The sandbox runs 3.9 GiB RAM, so the E2E uses the
  0.6B reader; `launch/qwen-chat.sh` ships the 1.7B default for real 16 GiB
  boxes and accepts `CHAT_MODEL_URL`/`CHAT_MODEL_FILE` overrides.)
- **GLiNER FP32 detection latency** — `scripts/probe_gliner_latency.py`
  over the real gliner_multi_pii-v1 ONNX export: 157 ms p50 / 166 ms p95
  at 200 words (2 CPU cores), 307 ms at 500 words, 571 ms at 1000 words.
  FP32 is the worst case (the gateway converts to int8 at setup); the
  PRD's 150-250 ms int8 budget is validated at the low end and these
  figures are now recorded in the PRD's engineering-targets table.

License: Apache-2.0 (this skeleton). Upstream engines keep their own
licenses (xberg MIT; anno, gaze dual MIT/Apache-2.0; Qwen3-Embedding and
xerj Apache-2.0; llama.cpp MIT).
