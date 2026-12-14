#!/usr/bin/env bash
# Provision the GLiNER FP32 model and the ONNX Runtime dylib for the neural
# detection engine ([detection] engine = "gliner", cargo feature `gliner`).
#
# Usage: ./launch/gliner-model.sh [dest]     (default dest: ./models)
set -euo pipefail

DEST="${1:-./models}"
GLINER="$DEST/gliner"
ORT="$DEST/onnxruntime"
ORT_VERSION="1.31.0"
BASE="https://huggingface.co/onnx-community/gliner_multi_pii-v1/resolve/main"

mkdir -p "$GLINER" "$ORT"

if [ ! -f "$GLINER/model.onnx" ]; then
  echo "downloading the FP32 checkpoint (~1.1 GiB, one-time)..."
  curl -L --fail -o "$GLINER/model.onnx" "$BASE/onnx/model.onnx"
fi
for f in tokenizer.json gliner_config.json config.json; do
  if [ ! -f "$GLINER/$f" ]; then
    curl -L --fail -o "$GLINER/$f" "$BASE/$f"
  fi
done

if [ ! -f "$ORT/onnxruntime-linux-x64-$ORT_VERSION/lib/libonnxruntime.so" ]; then
  echo "downloading onnxruntime $ORT_VERSION (CPU, ~60 MiB)..."
  curl -L --fail -o "$ORT/ort.tgz" \
    "https://github.com/microsoft/onnxruntime/releases/download/v$ORT_VERSION/onnxruntime-linux-x64-$ORT_VERSION.tgz"
  tar xzf "$ORT/ort.tgz" -C "$ORT"
  rm -f "$ORT/ort.tgz"
fi

ORT_LIB="$ORT/onnxruntime-linux-x64-$ORT_VERSION/lib/libonnxruntime.so"
echo
echo "model ready. Wire it up:"
echo "  export ORT_DYLIB_PATH=$ORT_LIB"
echo "  # haven.toml:"
echo "  #   [detection]"
echo "  #   engine = \"gliner\""
echo "  #   model_path = \"$GLINER\""
echo
echo "live-model tests (--test-threads=1 keeps one session alive):"
echo "  ORT_DYLIB_PATH=$ORT_LIB HAVEN_GLINER_MODEL=$GLINER \\"
echo "    cargo test -p haven-pipeline --features gliner -- --ignored --test-threads=1"
