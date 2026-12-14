# Launch wrappers

One-command startup for agents against the HAVEN proxy:

```sh
export HAVEN_PASSPHRASE="a-long-passphrase"        # vault encryption at rest
./launch/haven-claude.sh ./haven.toml              # Claude Code -> proxy
./launch/haven-codex.sh  ./haven.toml              # Codex        -> proxy
```

Both wrappers:

1. Build the gateway if `target/debug/haven-gateway` is missing.
2. Start it against your `haven.toml` unless `/v1/health` already answers.
3. Point the agent CLI at the proxy (`:8787`) instead of the provider.

## Search reader (local Qwen GGUF)

`/v1/search` runs against a **local Qwen GGUF embedding index** by default
(registered PRD deviation: this replaces the xerj sidecar as the reader):

```sh
./launch/qwen-serve.sh   # one-time model download (~640 MB), then serves
                         # /v1/embeddings on 127.0.0.1:8734 via llama-server
```

- Needs `llama-server` once: build llama.cpp with
  `cmake -B build -DLLAMA_CURL=OFF && cmake --build build --target llama-server -j`,
  or point `LLAMA_SERVER` at an existing binary.
- The gateway embeds the **clean** (pseudonymized) text of every ingested
  document into `<workspace>/.haven/index/` and answers `/v1/search` by
  cosine similarity. Queries stay local; the audit stores only their length.
- `backend = "sidecar"` in the `[search]` section restores the legacy xerj
  HTTP reader; `backend = "none"` disables search (fail closed).
4. `exec` the agent so signals/exit codes pass through.

## Answer reader (/v1/ask, ADR-10)

`POST /v1/ask` answers a question FROM the fact ledger (clean-text
passages) through a local instruct GGUF — the HAVEN-side re-implementation
of xerj's Query-1 contract, without the proprietary bundle:

```sh
./launch/qwen-chat.sh    # one-time model download (~1.6 GB Qwen3-1.7B Q8_0,
                         # official GGUF export), /v1/chat/completions on 127.0.0.1:8735
```

```toml
[search]
answers_url = "http://127.0.0.1:8735"    # unset => /v1/ask answers UNKNOWN (fail closed)
# answers_model = "qwen3-4b"             # forwarded to the endpoint; llama-server ignores it
```

- `/v1/ask` retrieves the top-k facts with the configured search reader,
  numbers them `[F1]..[Fn]` and instructs the model to answer ONLY from
  them (with citations) or reply exactly `UNKNOWN`. The envelope answers
  `{"status": "ANSWER"|"UNKNOWN", "answer", "reason", "reader", "evidence"}`.
- The reader prompt is provably clean: facts are cut from the
  pseudonymized text, so no original ever reaches the local model either.
- Without `answers_url`, endpoint down, empty retrieval or model
  abstention all degrade to `UNKNOWN` — never an error page, never a
  guess, never an egress. Audit stores the question length only.
- `GET /v1/facts?offset=&limit=` lists exactly what the ask path may
  quote (clean text only, paged).

The proxy tokenizes every string in the request and restores every string
in the response; the provider only ever sees pseudonymized text (PRD
chapter 2, figure 1). The workspace text itself never leaves the machine
either way: the gateway is loopback-only by default and refuses
non-loopback binds unless `[server] expose_network = true`.

## Neural detection engine (GLiNER ONNX)

`[detection] engine = "gliner"` fuses the rule packs with an in-process
GLiNER model (requires building the gateway with the `gliner` cargo
feature):

```sh
./launch/gliner-model.sh ./models   # one-time: FP32 checkpoint (~1.1 GiB)
                                    # + onnxruntime dylib
```

Then set `ORT_DYLIB_PATH` to the printed `libonnxruntime.so` path and give
`[detection] model_path = "./models/gliner"`. The checkpoint is
gliner_multi_pii-v1 (PII-trained, multilingual; registered PRD deviation
vs GLiNER 2.5 - the seam is version-agnostic, upgrading is a model swap).
Labels compete through the shared encoder prompt, so the shipped
`DEFAULT_LABELS` stay at the checkpoint's core PII vocabulary. Without the
feature or the model the gateway refuses to assemble - never a silent
fallback.

## Legal-corpus search (xerj sidecar, hybrid BM25 + kNN + RRF)

`[search] backend = "sidecar"` runs the REAL xerj engine
(github.com/xerj-org/xerj, Apache-2.0, one Rust binary, ES-compatible API
on 127.0.0.1:9200) and is the recommended reader for **legal corpora**:
BM25 nails exact references ("article L. 121-2", "décret n° ..."), the
kNN leg carries semantic recall, and the engine fuses both with RRF in a
single query (xerj.org/docs/recipes/hybrid-search).

```sh
./launch/xerj-provision.sh          # one-time: pinned release + official sha256, installed into ./bin
./launch/xerj-serve.sh ./var/xerj   # starts the node + CONTRACT PROBE (mappings, passage docs, hybrid rrf)
./launch/qwen-serve.sh              # the embedding half (shared with local mode)
```

NO-FORK POLICY: HAVEN never patches or forks the xerj source. The binary
is provisioned as an exact, checksum-verified release (default
`v1.0.0-rc.106`, musl static build; `XERJ_VERSION` / `XERJ_LIBC=gnu` to
override), and every startup replays the exact requests the pipeline
makes against a throwaway index — a release that breaks the API shape
fails loudly at the probe instead of silently inside search. Upgrading =
bump `XERJ_VERSION`, re-provision, restart: probe OK means upgrade safe.

- Ingest: the gateway splits clean text into article-aware passages
  (haven-pipeline/src/legal.rs: Article/Titre/Chapitre/all-caps/numbered
  headings, hierarchy anchors), embeds each passage with the local Qwen
  endpoint and pushes `PUT /{index_name}/_doc/{doc}__p{n}` documents with
  a cosine dense_vector mapping.
- Query: the gateway embeds the query (with the corpus `query_prefix`)
  and sends ONE hybrid request (match on content + knn on vector,
  `fusion = "rrf"`); hits come back in the same `{"hits": [{doc_id,
  score, snippet}]}` shape as the local reader.
- Out of scope per the PRD and kept out: the engine's proprietary
  Query-1/Reader-1 bundles (`--facts-model-dir`) and `rerank` (it ships
  results to an external API - egress is forbidden by the threat model;
  never enable `[rerank]` on the node). The fact CONTRACT itself is
  implemented HAVEN-side (ADR-10, see "Answer reader" above), so the
  engine needs none of those bundles.
- `--insecure` = no TLS/auth on a loopback-only bind (dev trust boundary);
  shared hosts run auth-on and export `XERJ_API_KEY`.

## Configuration contract

- Claude Code: `ANTHROPIC_BASE_URL` points at the proxy. The provider API
  key still travels in the headers and is forwarded upstream unchanged.
- Codex: a `[model_providers.haven]` entry in `~/.codex/config.toml`
  (appended once, never overwritten) with `base_url = http://127.0.0.1:8787/v1`.

These integration surfaces evolve; verify the exact variables/flags against
the current agent docs when you upgrade (PRD chapter 11 lists the expected
shapes).

## What the wrappers deliberately do NOT do

- No egress firewall rules: the gateway itself is the allowlist (it only
  talks to the upstream hosts you configure). If you want defense in depth,
  add an OS-level firewall rule for your user, tracked in PRD chapter 14.
- No secret storage: `HAVEN_PASSPHRASE` should come from your session
  environment or keychain, not be hardcoded here.
