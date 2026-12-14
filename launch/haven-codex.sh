#!/usr/bin/env bash
# haven-codex.sh — start HAVEN (if needed), ensure the Codex provider
# config points at the local pseudonymizing proxy, and launch Codex.
# PRD chapters 9 and 11.
#
# Usage:  ./launch/haven-codex.sh [haven.toml] [codex args...]
#
# Codex reads provider definitions from ~/.codex/config.toml. This wrapper
# appends a `haven` provider entry if missing (idempotent), then launches.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONFIG="${1:-$HERE/haven.toml}"
shift || true

# 1. build if missing
BIN="$HERE/target/debug/haven-gateway"
if [ ! -x "$BIN" ]; then
  (cd "$HERE" && cargo build -p haven-gateway)
fi

# 2. start the gateway unless already answering
if ! curl -sf --max-time 2 http://127.0.0.1:8090/v1/health >/dev/null 2>&1; then
  HAVEN_PASSPHRASE="${HAVEN_PASSPHRASE:-}" "$BIN" "$CONFIG" &
  sleep 1.5
fi
curl -sf --max-time 3 http://127.0.0.1:8090/v1/health >/dev/null || {
  echo "HAVEN gateway did not come up; aborting (see gateway logs above)." >&2
  exit 1
}

# 3. ensure the Codex provider entry exists (do not clobber user config)
CODEX_DIR="${CODEX_HOME:-$HOME/.codex}"
mkdir -p "$CODEX_DIR"
if ! grep -q 'model_providers.haven' "$CODEX_DIR/config.toml" 2>/dev/null; then
  cat >> "$CODEX_DIR/config.toml" <<'EOF'

[model_providers.haven]
name = "HAVEN local proxy"
base_url = "http://127.0.0.1:8787/v1"
env_key = "HAVEN_PROXY_KEY"
EOF
  echo "HAVEN: appended [model_providers.haven] to $CODEX_DIR/config.toml"
fi
export HAVEN_PROXY_KEY="${HAVEN_PROXY_KEY:-local-proxy-noop}"

echo "HAVEN: Codex -> http://127.0.0.1:8787/v1 (clean-only egress)"
exec codex --config model_provider="haven" "$@"
