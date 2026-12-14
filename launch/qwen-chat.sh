#!/usr/bin/env bash
# qwen-chat.sh — serve the local ANSWER reader for /v1/ask (ADR-10).
#
# Downloads (once) a Qwen3-Instruct GGUF and runs llama-server with the
# OpenAI-compatible /v1/chat/completions endpoint on 127.0.0.1:8735. The
# gateway `search.answers_url` points here. This is the HAVEN-side
# replacement for xerj's proprietary Query-1 bundle (674 MiB, no API):
# the model answers ONLY from the numbered clean facts the gateway
# retrieves, or abstains (UNKNOWN) - and it never leaves the machine.
#
# Env:
#   HAVEN_MODELS   where the GGUF is stored (default ~/.cache/haven-models)
#   LLAMA_SERVER   path to a llama-server binary; if unset, one is looked
#                  up in PATH, then in .cache/haven-llamacpp/llama.cpp/build
#   CHAT_CTX       context size (default 8192 - facts + question are short)
#
# Note: pick the smallest instruct GGUF that answers your corpus language
# well. The shipped default is Qwen3-1.7B (Q8_0, ~1.6 GB, official GGUF
# export, French-capable); it is a REASONING model - the gateway strips
# <think> blocks before applying the ANSWER/UNKNOWN contract, and the
# reader runs with --temp 0. The ask path stays fail-closed: without
# answers_url, /v1/ask answers UNKNOWN.
set -euo pipefail

MODELS_DIR="${HAVEN_MODELS:-$HOME/.cache/haven-models}"
# Override CHAT_MODEL_URL/CHAT_MODEL_FILE to run a different GGUF (e.g.
# a Qwen3-4B export); the contract is size-agnostic.
MODEL_URL="${CHAT_MODEL_URL:-https://huggingface.co/Qwen/Qwen3-1.7B-GGUF/resolve/main/Qwen3-1.7B-Q8_0.gguf}"
MODEL_FILE="${CHAT_MODEL_FILE:-$MODELS_DIR/Qwen3-1.7B-Q8_0.gguf}"
CTX="${CHAT_CTX:-8192}"

mkdir -p "$MODELS_DIR"
if [ ! -f "$MODEL_FILE" ]; then
  echo "HAVEN: downloading answer-reader GGUF -> $MODEL_FILE"
  curl -L --fail --retry 3 -o "$MODEL_FILE" "$MODEL_URL"
fi

if [ -z "${LLAMA_SERVER:-}" ]; then
  HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  for cand in "$(command -v llama-server || true)" \
              "$HERE/.cache/haven-llamacpp/llama.cpp/build/bin/llama-server" \
              "$HOME/.cache/haven-llamacpp/llama.cpp/build/bin/llama-server"; do
    if [ -n "$cand" ] && [ -x "$cand" ]; then LLAMA_SERVER="$cand"; break; fi
  done
fi
if [ -z "${LLAMA_SERVER:-}" ] || [ ! -x "${LLAMA_SERVER:-}" ]; then
  echo "llama-server not found. Build llama.cpp once:" >&2
  echo "  cmake -B build -DLLAMA_CURL=OFF && cmake --build build --target llama-server -j" >&2
  echo "or set LLAMA_SERVER=/path/to/llama-server" >&2
  exit 1
fi

echo "HAVEN: answer reader on http://127.0.0.1:8735/v1/chat/completions (model: $(basename "$MODEL_FILE"))"
exec "$LLAMA_SERVER" \
  --host 127.0.0.1 \
  --port 8735 \
  --ctx-size "$CTX" \
  --temp 0 \
  -m "$MODEL_FILE"
