#!/usr/bin/env bash
# haven-claude.sh — start HAVEN (if needed) and launch Claude Code against
# the local pseudonymizing proxy. PRD chapters 9 and 11.
#
# Usage:  ./launch/haven-claude.sh [haven.toml] [claude args...]
# Env:    HAVEN_PASSPHRASE (vault encryption; warns if unset)
#
# NOTE: environment variables accepted by Claude Code evolve; ANTHROPIC_BASE_URL
# is the documented gateway override. Re-check the current docs when you bump
# your Claude Code version (see PRD chapter 11 for the allowlist flags).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONFIG="${1:-$HERE/haven.toml}"
shift || true

# 1. build if missing (debug build is fine for local use)
BIN="$HERE/target/debug/haven-gateway"
if [ ! -x "$BIN" ]; then
  (cd "$HERE" && cargo build -p haven-gateway)
fi

# 2. start the gateway unless it is already answering
if ! curl -sf --max-time 2 http://127.0.0.1:8090/v1/health >/dev/null 2>&1; then
  HAVEN_PASSPHRASE="${HAVEN_PASSPHRASE:-}" "$BIN" "$CONFIG" &
  sleep 1.5
fi
curl -sf --max-time 3 http://127.0.0.1:8090/v1/health >/dev/null || {
  echo "HAVEN gateway did not come up; aborting (see gateway logs above)." >&2
  exit 1
}

# 3. point Claude Code at the local proxy. The provider API key still goes
#    through to the upstream; it never sees workspace text un-tokenized.
export ANTHROPIC_BASE_URL="${ANTHROPIC_BASE_URL:-http://127.0.0.1:8787}"

echo "HAVEN: Claude Code -> $ANTHROPIC_BASE_URL (clean-only egress)"
exec claude "$@"
