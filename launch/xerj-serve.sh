#!/usr/bin/env bash
# Run the xerj sidecar - the real engine (Apache-2.0,
# github.com/xerj-org/xerj) - for legal-corpus hybrid search.
#
# NO-FORK POLICY (see README "Upgrading xerj without forking"): HAVEN
# talks to xerj only through its documented surfaces - the ES-compatible
# API and CLI flags. This script:
#   1. prefers the pinned binary installed by xerj-provision.sh
#      (verified against the official SHA256), falling back to PATH;
#   2. starts the node with the dev trust boundary (loopback, no TLS);
#   3. runs a CONTRACT PROBE: it replays the exact requests HAVEN makes
#      (index mappings, passage docs, hybrid BM25+kNN+RRF search) against
#      a throwaway index, so an upstream release that breaks the contract
#      fails loudly here instead of silently inside HAVEN.
#
# Usage: ./launch/xerj-serve.sh [data-dir]     (default: ./var/xerj)
set -euo pipefail

DEST="${1:-./var/xerj}"
mkdir -p "$DEST"

BIN="${XERJ_BIN:-}"
if [ -z "$BIN" ]; then
  if [ -x ./bin/xerj ]; then
    BIN=./bin/xerj
  elif command -v xerj >/dev/null 2>&1; then
    BIN=xerj
  else
    echo "no xerj binary - provisioning the pinned release..."
    ./launch/xerj-provision.sh
    BIN=./bin/xerj
  fi
fi

echo "starting xerj node ($("$BIN" --version 2>/dev/null || echo unknown);"
echo "dev trust boundary: --insecure = no TLS/auth, loopback bind only -"
echo "fine on a personal machine, NOT on shared hosts)"

# Stale-node guard: if 9200 already serves an xerj node, this script would
# silently attach to THAT instance (and its probe would validate someone
# else's process). Fail loudly instead.
if curl -s --max-time 1 localhost:9200/ | grep -q '"tagline"'; then
  echo "CONTRACT PROBE FAILED: something already listens on 127.0.0.1:9200" >&2
  echo "(a stale xerj node? kill it or move this one: --port <BASE>)" >&2
  exit 1
fi

"$BIN" --insecure --data-dir "$DEST" &
XERJ_PID=$!

# Wait until the node answers. Readiness = the ES-compat root endpoint
# (GET / advertises the cluster version). /_facts is NOT a readiness
# probe: it serves the optional XERJ-Query engine and answers 404 with
# "start the server with --facts-model-dir" when that bundle is not
# loaded - which is HAVEN's default (facts stay out of scope).
READY=0
for _ in $(seq 1 60); do
  # process liveness FIRST: a node that died at bind time never becomes
  # ready even if ANOTHER node (stale) still answers the port.
  if ! kill -0 "$XERJ_PID" 2>/dev/null; then
    break
  fi
  if curl -s --max-time 2 localhost:9200/ | grep -q '"tagline"'; then
    READY=1
    break
  fi
  sleep 0.5
done
if [ "$READY" = 0 ]; then
  echo "CONTRACT PROBE FAILED: the xerj node never became ready" >&2
  echo "(process died or port taken - check the node output above; a" >&2
  echo "glibc-built binary on an older host is a common cause: use the" >&2
  echo "static musl build, XERJ_LIBC=musl ./launch/xerj-provision.sh)" >&2
  kill "$XERJ_PID" 2>/dev/null || true
  exit 1
fi

# ---------------------------------------------------------------------------
# Contract probe: replay the four documented requests haven-pipeline makes.
# Any drift in a new xerj release shows up HERE, as a loud failure, not as
# a silently broken search backend. Probe index is throwaway and deleted.
# ---------------------------------------------------------------------------
PROBE="haven_contract_probe_$$"
fail() { echo "CONTRACT PROBE FAILED: $1" >&2; echo
  echo "This xerj release no longer speaks the API HAVEN depends on." >&2
  echo "Pin the previous release: XERJ_VERSION=<old-tag> ./launch/xerj-provision.sh" >&2
  curl -s -X DELETE "localhost:9200/$PROBE" >/dev/null 2>&1 || true
  kill "$XERJ_PID" 2>/dev/null || true
  exit 1; }

# 1) index creation with HAVEN's exact mappings
curl -s -o /dev/null -X PUT "localhost:9200/$PROBE" -H 'content-type: application/json' -d '{
  "mappings": { "properties": {
    "content":    { "type": "text" },
    "vector":     { "type": "dense_vector", "dims": 64, "similarity": "cosine" },
    "source_id":  { "type": "keyword" },
    "passage_no": { "type": "integer" },
    "anchor":     { "type": "text" }
  } }
}' || true
[ "$(curl -s -o /dev/null -w '%{http_code}' localhost:9200/$PROBE)" = "200" ] \
  || fail "PUT index (mappings) rejected"

# 2) passage doc indexing with HAVEN's id convention
[ "$(curl -s -o /dev/null -w '%{http_code}' -X PUT "localhost:9200/$PROBE/_doc/probe__p1" \
    -H 'content-type: application/json' \
    -d '{"content":"sonde de contrat","source_id":"probe","passage_no":1,"anchor":"","vector":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]}')" = "201" ] \
  || fail "PUT /_doc/{id}__p{n} rejected"

# 3) hybrid BM25 + kNN + RRF search shape
RESP="$(curl -s -X POST "localhost:9200/$PROBE/_search" -H 'content-type: application/json' -d '{
  "size": 3,
  "query": { "hybrid": { "queries": [
    { "query": { "match": { "content": "sonde" } }, "weight": 1.0 },
    { "query": { "knn": { "field": "vector", "query_vector": [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0], "k": 3 } },
      "weight": 1.0 }
  ], "fusion": "rrf" } }
}')" || fail "POST /_search (hybrid rrf) rejected"
echo "$RESP" | grep -q '"hits"' || fail "search response lacks hits.hits structure"

# 4) cleanup + report
curl -s -o /dev/null -X DELETE "localhost:9200/$PROBE"
echo "contract probe: OK (index mappings, passage docs, hybrid rrf search)"

cat <<EOF

xerj node ready (pid $XERJ_PID, data dir $DEST). Wire it into haven.toml:

  [search]
  backend = "sidecar"
  base_url = "http://127.0.0.1:9200"
  # index_name = "haven_clean"     # xerj index for clean passages
  # passage_chars = 1200           # article-aware chunking budget

and start llama-server for the embedding half of the hybrid query:

  ./launch/qwen-serve.sh

On a shared host, run auth-on instead: drop --insecure, then export
XERJ_API_KEY="\$(cat $DEST/admin.key)" for the CLI and add an
Authorization header bridge in front of the gateway sidecar calls.

Upgrading xerj: XERJ_VERSION=<new-tag> ./launch/xerj-provision.sh, then
restart this script - the probe re-proves the contract. No fork ever.
EOF
wait "$XERJ_PID"
