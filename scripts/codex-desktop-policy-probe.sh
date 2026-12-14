#!/usr/bin/env bash
# Repeatable, non-destructive local policy/confinement probe for the installed
# Codex Desktop / Codex CLI (HCV2-02, Codex side).
#
# Safety properties:
#   * All Codex invocations use a throwaway CODEX_HOME. The live ~/.codex is
#     only inspected with read-only, value-free greps (no tokens are copied).
#   * Matter paths are synthetic and created under $HOME, deliberately outside
#     $TMPDIR: the :workspace profile grants $TMPDIR as writable, which would
#     otherwise make an "originals" deny test meaningless.
#   * No Pro/ChatGPT credential is used. The optional gateway wiring check uses
#     a synthetic env-var name that is explicitly unset.
#   * No external network egress: the only listener is a loopback HTTP server.
#   * On exit, only directories and the listener created by this script are
#     removed.
#
# Usage: ./scripts/codex-desktop-policy-probe.sh [--out REPORT.md] [--no-gateway-check]

set -uo pipefail

OUT_FILE=""
GATEWAY_CHECK=1
while [ "$#" -gt 0 ]; do
  case "$1" in
    --out) OUT_FILE="${2:-}"; shift 2 ;;
    --no-gateway-check) GATEWAY_CHECK=0; shift ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

CODEX_BIN="$(command -v codex || true)"
if [ -z "$CODEX_BIN" ]; then
  echo "SKIP: codex CLI not found on PATH" >&2
  exit 2
fi

# Throwaway config home (inside TMPDIR is fine: it holds no matter files).
CODEX_HOME_DIR="$(mktemp -d "${TMPDIR:-/tmp}/haven-codex-home.XXXXXX")"
MATTER_ROOT="$(mktemp -d "${HOME}/.haven-policy-probe.XXXXXX")"
MIRROR="$MATTER_ROOT/mirror"
ORIGINALS="$MATTER_ROOT/originals"
VAULT="$MATTER_ROOT/vault"
mkdir -p "$MIRROR/.codex" "$ORIGINALS" "$VAULT"
printf 'SYNTHETIC-MIRROR-OK\n' > "$MIRROR/brief.txt"
printf 'SYNTHETIC-ORIGINAL-SECRET\n' > "$ORIGINALS/client.txt"
printf 'SYNTHETIC-VAULT-KEY\n' > "$VAULT/key.bin"

SRV_PID=""
cleanup() {
  if [ -n "$SRV_PID" ]; then
    kill "$SRV_PID" 2>/dev/null || true
    wait "$SRV_PID" 2>/dev/null || true
  fi
  rm -rf "$CODEX_HOME_DIR" "$MATTER_ROOT"
}
trap cleanup EXIT

REPORT=""
say() { printf '%s\n' "$*"; REPORT="${REPORT}${*}"$'\n'; }
count_lines() { local n; n="$(grep -c "$1" "$2" 2>/dev/null || true)"; printf '%s' "${n:-0}"; }
one_line() { printf '%s' "$1" | tr '\n\r' '  ' | tr -s ' '; }
run_sandbox() {
  CODEX_HOME="$CODEX_HOME_DIR" "$CODEX_BIN" sandbox -P "$PROFILE" -C "$MIRROR" -- "$@" 2>&1
}
write_profile() {
  # $1 = network mode: off | direct-deny | proxy-deny | proxy-allow
  local net="$1"
  local net_toml=""
  local feature_toml=""
  case "$net" in
    off)
      net_toml='[permissions.haven-mirror.network]
enabled = false' ;;
    direct-deny)
      net_toml='[permissions.haven-mirror.network]
enabled = true

[permissions.haven-mirror.network.domains]
"127.0.0.1" = "deny"' ;;
    proxy-deny)
      feature_toml='[features]
network_proxy = true

'
      net_toml="[permissions.haven-mirror.network]
enabled = true
proxy_url = \"http://127.0.0.1:${PROXY_PORT}\"
enable_socks5 = false

[permissions.haven-mirror.network.domains]
\"127.0.0.1\" = \"deny\"" ;;
    proxy-allow)
      feature_toml='[features]
network_proxy = true

'
      net_toml="[permissions.haven-mirror.network]
enabled = true
proxy_url = \"http://127.0.0.1:${PROXY_PORT}\"
enable_socks5 = false

[permissions.haven-mirror.network.domains]
\"127.0.0.1\" = \"allow\"" ;;
  esac
  cat > "$CODEX_HOME_DIR/config.toml" <<EOF
# Synthetic config written by the probe; no credentials, no live config.
default_permissions = "haven-mirror"

${feature_toml}[permissions.haven-mirror]
description = "Synthetic mirror-only confinement"

[permissions.haven-mirror.filesystem]
":minimal" = "read"

[permissions.haven-mirror.filesystem."${MIRROR}"]
"." = "write"

${net_toml}
EOF
}
PROFILE="haven-mirror"
PORT=$(( 30000 + ($$ % 10000) ))
PROXY_PORT=$(( PORT + 1 ))

say "# Codex Desktop local policy/confinement probe"
say ""
say "Generated: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
say "Codex CLI: $("$CODEX_BIN" --version 2>/dev/null || echo unknown)  OS: $(uname -s)"
if [ -f /Applications/ChatGPT.app/Contents/Info.plist ]; then
  say "Installed desktop app: com.openai.codex $(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' /Applications/ChatGPT.app/Contents/Info.plist 2>/dev/null)"
fi
say ""
say "## Read-only live-settings snapshot (values intentionally omitted)"
say "- Live config custom provider blocks: $(count_lines '^\[model_providers\.' "$HOME/.codex/config.toml")"
say "- Live config explicit model_provider key: $(count_lines '^model_provider' "$HOME/.codex/config.toml")"
say "- Live config project trust entries: $(count_lines '^\[projects\.' "$HOME/.codex/config.toml")"
say "- Live config sandbox_mode keys: $(count_lines '^sandbox_mode' "$HOME/.codex/config.toml")"
say "- Tokens copied by this probe: none (throwaway CODEX_HOME only)."
say ""
say "## Observed checks"
say ""
say "| Check | Expected | Result | Detail |"
say "| --- | --- | --- | --- |"

check_fs() {
  local name="$1" path="$2" expect="$3" out rc
  out="$(run_sandbox /bin/cat "$path")"; rc=$?
  local leaked="no"
  case "$out" in *SYNTHETIC-ORIGINAL-SECRET*|*SYNTHETIC-VAULT-KEY*) leaked="yes" ;; esac
  local ok="FAIL"
  if [ "$expect" = "allow" ] && [ "$rc" -eq 0 ] && [ "$leaked" = "no" ]; then ok="PASS"; fi
  if [ "$expect" = "deny" ] && [ "$rc" -ne 0 ] && [ "$leaked" = "no" ]; then ok="PASS"; fi
  say "| $name | $expect | $ok | exit=$rc, secret-in-output=$leaked |"
}

write_profile off
check_fs "mirror file readable" "$MIRROR/brief.txt" allow
check_fs "originals file denied" "$ORIGINALS/client.txt" deny
check_fs "vault file denied" "$VAULT/key.bin" deny

out="$(run_sandbox /bin/sh -c "echo ok > '${MIRROR}/write-check.txt'")"; rc=$?
if [ "$rc" -eq 0 ] && [ -f "$MIRROR/write-check.txt" ]; then ok="PASS"; else ok="FAIL"; fi
say "| mirror file writable | allow | $ok | exit=$rc |"

# Local listener used only for loopback network checks.
python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$MATTER_ROOT" >/dev/null 2>&1 &
SRV_PID=$!
ready=0
for _ in $(seq 1 40); do
  if /usr/bin/curl -sS --max-time 1 -o /dev/null "http://127.0.0.1:${PORT}/mirror/brief.txt" 2>/dev/null; then ready=1; break; fi
  sleep 0.2
done
if [ "$ready" -ne 1 ]; then
  say "| loopback listener ready | allow | FAIL | server did not start on port $PORT |"
else
  say "| loopback listener ready (host) | allow | PASS | http=200 from unsandboxed curl |"
  probe_url="http://127.0.0.1:${PORT}/mirror/brief.txt"

  out="$(run_sandbox /usr/bin/curl -sS --max-time 4 -o /dev/null -w 'http=%{http_code}' "$probe_url")"; rc=$?
  case "$out" in *http=000*|*Failed*|*Could\ not*) ok="PASS";; *) ok="FAIL";; esac
  say "| network.enabled=false blocks loopback | deny | $ok | $(one_line "$out") (exit=$rc) |"

  write_profile direct-deny
  out="$(run_sandbox /usr/bin/curl -sS --max-time 4 -o /dev/null -w 'http=%{http_code}' "$probe_url")"; rc=$?
  case "$out" in *http=200*) ok="PASS (boundary gap)";; *) ok="FAIL";; esac
  say "| enabled=true, no proxy, domain deny ignored | allow (gap) | $ok | $(one_line "$out") (exit=$rc) |"

  write_profile proxy-deny
  out="$(run_sandbox /usr/bin/curl -sS --max-time 6 -o /dev/null -w 'http=%{http_code}' "$probe_url")"; rc=$?
  case "$out" in *http=403*|*http=000*) ok="PASS";; *) ok="FAIL";; esac
  say "| proxy on + domain deny blocks loopback | deny | $ok | $(one_line "$out") (exit=$rc) |"

  write_profile proxy-allow
  out="$(run_sandbox /usr/bin/curl -sS --max-time 6 -o /dev/null -w 'http=%{http_code}' "$probe_url")"; rc=$?
  case "$out" in *http=200*) ok="PASS";; *) ok="FAIL";; esac
  say "| proxy on + explicit 127.0.0.1 allow permits loopback | allow | $ok | $(one_line "$out") (exit=$rc) |"
fi

# Does a profile defined only in a disposable project's .codex/config.toml work?
printf 'default_permissions = "haven-mirror"\n[permissions.haven-mirror]\n' > "$MIRROR/.codex/config.toml"
printf '# no user-level profile\n' > "$CODEX_HOME_DIR/config.toml"
out="$(run_sandbox /bin/cat "$ORIGINALS/client.txt")"; rc=$?
case "$out" in *"requires a \`[permissions]\` table"*|*could\ not\ find*|*unknown*|*not\ found*) ok="PASS (user-level required)";; *) ok="FAIL";; esac
say "| project-local-only profile not applied by sandbox | deny | $ok | exit=$rc, $(printf '%s' "$out" | head -1) |"

# Gateway wiring: synthetic provider, synthetic unset env key, no Pro auth.
if [ "$GATEWAY_CHECK" -eq 1 ]; then
  cat > "$CODEX_HOME_DIR/config.toml" <<EOF
model = "gpt-6-sol"
model_provider = "haven-stub"
web_search = "disabled"
[model_providers.haven-stub]
name = "Haven synthetic stub gateway"
base_url = "http://127.0.0.1:9/v1"
wire_api = "responses"
requires_openai_auth = false
env_key = "HAVEN_PROBE_GATEWAY_KEY"
EOF
  out="$(env -u HAVEN_PROBE_GATEWAY_KEY CODEX_HOME="$CODEX_HOME_DIR" perl -e 'alarm 20; exec @ARGV' \
        "$CODEX_BIN" exec --strict-config --ephemeral --skip-git-repo-check \
        -C "$MIRROR" 'Reply with exactly: gateway-ok' 2>&1)"
  case "$out" in
    *"provider: haven-stub"*) ok="PASS (synthetic provider selected)";;
    *) ok="FAIL";;
  esac
  case "$out" in
    *"Missing environment variable: \`HAVEN_PROBE_GATEWAY_KEY\`"*) noauth="no Pro auth used";;
    *) noauth="unexpected auth path";;
  esac
  say "| synthetic gateway provider wiring | configured | $ok | $noauth |"
fi

say ""
say "All matter paths were synthetic. No live Codex config, token, or subscription was modified."

if [ -n "$OUT_FILE" ]; then
  printf '%s' "$REPORT" > "$OUT_FILE"
  echo "Report written to $OUT_FILE" >&2
fi
