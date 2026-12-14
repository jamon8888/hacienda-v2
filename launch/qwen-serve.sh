#!/usr/bin/env bash
# qwen-serve.sh — serve embeddings for the HAVEN local search reader.
#
# Downloads (once) the Qwen3-Embedding-0.6B GGUF model and runs llama.cpp's
# llama-server with the OpenAI-compatible /v1/embeddings endpoint on
# 127.0.0.1:8734. The gateway default `search.embeddings_url` points here.
#
# Env:
#   HAVEN_MODELS   where the GGUF is stored (default ~/.cache/haven-models)
#   LLAMA_SERVER   path to a llama-server binary; if unset, one is looked
#                  up in PATH, then in .cache/haven-llamacpp/llama.cpp/build
#
# Note: Qwen3-Embedding uses last-token pooling -> --pooling last.
# Re-check the model card when you switch to a different GGUF.
set -euo pipefail

MODELS_DIR="${HAVEN_MODELS:-$HOME/.cache/haven-models}"
MODEL_URL="https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/main/Qwen3-Embedding-0.6B-Q8_0.gguf"
MODEL_FILE="$MODELS_DIR/Qwen3-Embedding-0.6B-Q8_0.gguf"

mkdir -p "$MODELS_DIR"
if [ ! -f "$MODEL_FILE" ]; then
  echo "HAVEN: downloading Qwen3-Embedding-0.6B GGUF (~640 MB) -> $MODEL_FILE"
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

echo "HAVEN: embeddings on http://127.0.0.1:8734/v1/embeddings (model: $(basename "$MODEL_FILE"))"
exec "$LLAMA_SERVER" \
  --host 127.0.0.1 \
  --port 8734 \
  --embedding \
  --pooling last \
  --ctx-size 2048 \
  -m "$MODEL_FILE"
