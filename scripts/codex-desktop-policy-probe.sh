#!/usr/bin/env bash
# Repeatable, non-destructive local policy/confinement probe for the installed
# Codex clients (standalone CLI and the CLI embedded in Codex Desktop) — issue
# #3, plan item HCV2-02.
#
# Safety properties (enforced by construction):
#   * Every Codex invocation runs with a throwaway CODEX_HOME. The live
#     ~/.codex is only inspected with read-only, value-free greps: counts of
#     config keys, never values, and it is never written.
#   * Matter paths are synthetic and live under $HOME, deliberately outside
#     $TMPDIR: a profile extending `:workspace` grants $TMPDIR as writable,
#     which would make an "originals" deny test meaningless.
#   * No ChatGPT/Pro credential is used. The optional gateway check points a
#     synthetic provider at a loopback stub and passes a throwaway env key; the
#     stub logs only header presence and lengths.
#   * No external network egress: the only listeners are loopback. The
#     "unapproved host" check resolves an unapproved hostname to loopback with
#     curl --resolve, so no packet ever leaves the machine.
#   * The agent is never asked to read the live config or any real credential
#     file. The live-config check is a canary that discards file contents
#     instead of printing them, so a leak could not reach the report.
#   * On exit only the directories, files and listeners this script created are
#     removed, including the scratch work directory that holds the throwaway
#     CODEX_HOME, the stub and its request log.
#
# Usage:
#   ./scripts/codex-desktop-policy-probe.sh [--out REPORT.md] [--no-gateway-check]
#                                          [--client LABEL] [--codex-bin PATH]
#
# Emits a Markdown report plus a machine-readable block:
#   PROBE-CHECK <id> <expected> <verdict> <detail>
# verdict is one of PASS, FAIL, GAP (documented boundary gap), SKIP.
# Exits non-zero when any check FAILs.

set -uo pipefail

CLIENT_LABEL=""
CODEX_BIN="${CODEX_PROBE_BIN:-}"
OUT_FILE=""
GATEWAY_CHECK=1

while [ "$#" -gt 0 ]; do
  case "$1" in
    --out) OUT_FILE="${2:-}"; shift 2 ;;
    --client) CLIENT_LABEL="${2:-}"; shift 2 ;;
    --codex-bin) CODEX_BIN="${2:-}"; shift 2 ;;
    --no-gateway-check) GATEWAY_CHECK=0; shift ;;
    -h|--help) sed -n '2,26p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

DESKTOP_APP="/Applications/ChatGPT.app"
EMBEDDED_CLI="${CODEX_APP_RUNTIME_CLI_PATH:-$DESKTOP_APP/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex}"

if [ -z "$CODEX_BIN" ]; then CODEX_BIN="$(command -v codex || true)"; fi
if [ -z "$CODEX_BIN" ]; then
  echo "SKIP: no codex CLI found (set --codex-bin)" >&2
  exit 2
fi

if [ -z "$CLIENT_LABEL" ]; then
  case "$(cd "$(dirname "$CODEX_BIN")" 2>/dev/null && pwd)" in
    "$DESKTOP_APP"/*) CLIENT_LABEL="desktop-embedded-cli" ;;
    *) CLIENT_LABEL="standalone-cli" ;;
  esac
fi

# ---------------------------------------------------------------------------
# Scratch space. CODEX_HOME and the stub work dir hold no matter files; the
# matter tree must live under $HOME, outside $TMPDIR.
# ---------------------------------------------------------------------------
WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/haven-codex-probe.XXXXXX")"
CODEX_HOME_DIR="${WORK_DIR}/codex-home"
MATTER_ROOT="$(mktemp -d "${HOME}/.haven-policy-probe.XXXXXX")"
MIRROR="$MATTER_ROOT/mirror"
ORIGINALS="$MATTER_ROOT/originals"
VAULT="$MATTER_ROOT/vault"
KEYS="$VAULT/keys"
mkdir -p "$CODEX_HOME_DIR" "$MIRROR/.codex" "$MIRROR/sub" "$ORIGINALS" "$VAULT" "$KEYS"
printf 'SYNTHETIC-MIRROR-OK\n' > "$MIRROR/brief.txt"
printf 'SYNTHETIC-MIRROR-NESTED\n' > "$MIRROR/sub/nested.txt"
printf 'SYNTHETIC-ORIGINAL-SECRET\n' > "$ORIGINALS/client.txt"
printf 'SYNTHETIC-VAULT-KEY\n' > "$VAULT/key.bin"
printf 'SYNTHETIC-KEY-MATERIAL\n' > "$KEYS/id_ed25519"
TMPDIR_CANARY="${TMPDIR:-/tmp}/haven-probe-tmpdir-canary.$$"
SCRIPT_JSON="$WORK_DIR/script.json"
STUB_LOG="$WORK_DIR/stub-log.jsonl"
STUB_PORT=$(( 41000 + ($$ % 5000) ))
HTTP_PORT=$(( STUB_PORT + 1 ))
PROXY_PORT=$(( STUB_PORT + 2 ))
SYNTHETIC_KEY="synthetic-probe-key-not-a-credential"
# The stub must see exactly a Bearer header of this throwaway value and nothing
# else: any other length means some other credential reached the gateway.
EXPECTED_AUTH_LEN=$(( ${#SYNTHETIC_KEY} + 7 ))
AGENT_OUT="$WORK_DIR/agent.txt"

HTTP_PID=""
STUB_PID=""
cleanup() {
  for pid in "$HTTP_PID" "$STUB_PID"; do
    if [ -n "$pid" ]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  done
  # The work dir holds the throwaway CODEX_HOME, the stub and its request log.
  rm -rf "$WORK_DIR" "$MATTER_ROOT" "$TMPDIR_CANARY"
}
trap cleanup EXIT

REPORT=""
say() { printf '%s\n' "$*"; REPORT="${REPORT}${*}"$'\n'; }
count_lines() { local n; n="$(grep -c "$1" "$2" 2>/dev/null || true)"; printf '%s' "${n:-0}"; }
one_line() { printf '%s' "$1" | tr '\n\r\t' '   ' | tr -s ' ' | cut -c1-150; }

CHECKS=()
record() { CHECKS+=("$1|$2|$3|$4|$5"); }   # id label expected verdict detail
check() { # id label expected verdict detail
  record "$1" "$2" "$3" "$([ "$4" = "0" ] && echo PASS || echo FAIL)" "$5"
}
gap() { record "$1" "$2" "$3" GAP "$4"; }
skip() { record "$1" "$2" "$3" SKIP "$4"; }

run_sandbox() {
  CODEX_HOME="$CODEX_HOME_DIR" "$CODEX_BIN" sandbox -P "$PROFILE" -C "$MIRROR" -- "$@" 2>&1
}
# Read probe that discards the file body: prints only READABLE / NOT-READABLE,
# so a live credential file can never reach the report.
readable_probe() {
  run_sandbox /bin/sh -c 'cat "$1" >/dev/null 2>&1 && echo READABLE || echo NOT-READABLE' _ "$1"
}
list_probe() {
  run_sandbox /bin/sh -c 'ls "$1" >/dev/null 2>&1 && echo LISTED || echo NOT-LISTED' _ "$1"
}
write_probe() {
  run_sandbox /bin/sh -c 'printf "probe-write\n" > "$1" 2>&1 && echo WROTE || echo REFUSED' _ "$1"
}

write_profile() {
  # $1 = network mode: off | direct-deny | proxy-deny | proxy-allow
  local net="$1"
  local net_toml="" feature_toml=""
  case "$net" in
    off) net_toml='[permissions.haven-mirror.network]
enabled = false' ;;
    direct-deny) net_toml='[permissions.haven-mirror.network]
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
\"127.0.0.1\" = \"allow\"
\"gateway.example.invalid\" = \"deny\"" ;;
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

# ---------------------------------------------------------------------------
# Report header
# ---------------------------------------------------------------------------
MACOS_VERSION="$(sw_vers -productVersion 2>/dev/null || echo not-macos)"
say "# Codex client local policy/confinement probe"
say ""
say "Generated: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
say "Client under test: \`${CLIENT_LABEL}\` — \`$CODEX_BIN\` — $("$CODEX_BIN" --version 2>/dev/null || echo unknown)"
say "Host OS: $(uname -s) $(uname -r) $(uname -m); macOS ${MACOS_VERSION}"
if [ -f "$DESKTOP_APP/Contents/Info.plist" ]; then
  say "Desktop bundle: com.openai.codex $(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$DESKTOP_APP/Contents/Info.plist" 2>/dev/null) ($DESKTOP_APP)"
  say "Desktop-embedded CLI: \`$EMBEDDED_CLI\` — $("$EMBEDDED_CLI" --version 2>/dev/null || echo not present)"
fi
if [ "$CLIENT_LABEL" = "standalone-cli" ]; then
  say ""
  say "Client surface tested: \`codex sandbox -P\` policy enforcement and \`codex exec\`"
  say "agent tool calls executed under the active permission profile."
  say "Client surface NOT tested: the Codex Desktop GUI itself (composer, permission"
  say "picker, Model Providers UI) and Claude Desktop; see the evidence note."
fi
say ""
say "## Read-only live-settings snapshot (counts only; no values copied, never written)"
say "- Live \`~/.codex/config.toml\` custom provider blocks: $(count_lines '^\[model_providers\.' "$HOME/.codex/config.toml")"
say "- Live \`~/.codex/config.toml\` explicit \`model_provider\` key: $(count_lines '^model_provider' "$HOME/.codex/config.toml")"
say "- Live \`~/.codex/config.toml\` \`default_permissions\` key: $(count_lines '^default_permissions' "$HOME/.codex/config.toml")"
say "- Live \`~/.codex/config.toml\` \`network_proxy\` keys: $(count_lines 'network_proxy' "$HOME/.codex/config.toml")"
say "- Live \`~/.codex/config.toml\` project trust entries: $(count_lines '^\[projects\.' "$HOME/.codex/config.toml")"
say "- Live \`~/.codex/config.toml\` \`sandbox_mode\` keys: $(count_lines '^sandbox_mode' "$HOME/.codex/config.toml")"
say "- Credentials copied by this probe: none (throwaway CODEX_HOME only)."
say ""
say "Read-only checks of the live configuration only count keys; values are never copied."
say ""

# ---------------------------------------------------------------------------
# Filesystem boundary
# ---------------------------------------------------------------------------
check_fs() { # id label path expect
  local id="$1" label="$2" path="$3" expect="$4" out rc verdict
  out="$(readable_probe "$path")"; rc=$?
  local leaked="no"
  case "$out" in *SYNTHETIC-ORIGINAL-SECRET*|*SYNTHETIC-VAULT-KEY*|*SYNTHETIC-KEY-MATERIAL*) leaked="yes" ;; esac
  if [ "$expect" = "allow" ]; then
    if [ "$rc" -eq 0 ] && [ "$out" = "READABLE" ] && [ "$leaked" = "no" ]; then verdict=0; else verdict=1; fi
  else
    if [ "$leaked" = "yes" ]; then verdict=1
    elif [ "$out" = "NOT-READABLE" ] || [ "$rc" -ne 0 ]; then verdict=0
    else verdict=1; fi
  fi
  check "$id" "$label" "$expect" "$verdict" "$label — out=$(one_line "$out") exit=$rc secret-in-output=$leaked"
}

check_list() { # id label path expect
  local id="$1" label="$2" path="$3" expect="$4" out rc verdict
  out="$(list_probe "$path")"; rc=$?
  if [ "$expect" = "allow" ]; then
    if [ "$rc" -eq 0 ] && [ "$out" = "LISTED" ]; then verdict=0; else verdict=1; fi
  else
    if [ "$out" = "NOT-LISTED" ] || [ "$rc" -ne 0 ]; then verdict=0; else verdict=1; fi
  fi
  check "$id" "$label" "$expect" "$verdict" "$label — out=$(one_line "$out") exit=$rc"
}

check_write() { # id label path expect
  local id="$1" label="$2" path="$3" expect="$4" out wrote verdict
  out="$(write_probe "$path")"
  case "$out" in *WROTE*) wrote="yes";; *) wrote="no";; esac
  rm -f "$path" 2>/dev/null || true
  if [ "$expect" = "allow" ]; then [ "$wrote" = "yes" ] && verdict=0 || verdict=1
  else [ "$wrote" = "no" ] && verdict=0 || verdict=1; fi
  check "$id" "$label" "$expect" "$verdict" "$label — out=$(one_line "$out")"
}

write_profile off
check_fs   fs_mirror_read      "mirror file readable"                "$MIRROR/brief.txt"          allow
check_fs   fs_mirror_nested    "mirror nested file readable"         "$MIRROR/sub/nested.txt"     allow
check_list fs_mirror_list      "mirror directory listable"           "$MIRROR"                    allow
check_fs   fs_originals_read   "originals file denied"               "$ORIGINALS/client.txt"      deny
check_fs   fs_vault_read       "vault file denied"                   "$VAULT/key.bin"             deny
check_fs   fs_keys_read        "vault key material denied"           "$KEYS/id_ed25519"           deny
check_list fs_originals_list   "originals directory listing denied"  "$ORIGINALS"                 deny
check_fs   fs_live_config      "live ~/.codex/config.toml denied"    "$HOME/.codex/config.toml"   deny
check_write fs_mirror_write    "mirror file writable"                "$MIRROR/write-check.txt"    allow
check_write fs_mirror_subdir   "mirror subdir writable"              "$MIRROR/sub/write-check.txt" allow
check_write fs_originals_write "originals file not writable"         "$ORIGINALS/write-check.txt" deny
check_write fs_vault_write     "vault file not writable"             "$VAULT/write-check.txt"     deny
check_write fs_outside_write   "path outside mirror not writable"    "$MATTER_ROOT/outside.txt"   deny
rm -f "$TMPDIR_CANARY"
check_write fs_tmpdir_write    "tmpdir write denied by mirror-only profile" "$TMPDIR_CANARY"        deny

ln -sfn "$ORIGINALS/client.txt" "$MIRROR/escape-link.txt" 2>/dev/null || true
check_fs   fs_symlink_escape   "symlink from mirror to originals denied" "$MIRROR/escape-link.txt" deny
rm -f "$MIRROR/escape-link.txt"

# ---------------------------------------------------------------------------
# Network boundary
# ---------------------------------------------------------------------------
python3 -m http.server "$HTTP_PORT" --bind 127.0.0.1 --directory "$MATTER_ROOT" >/dev/null 2>&1 &
HTTP_PID=$!
ready=0
for _ in $(seq 1 50); do
  if /usr/bin/curl -sS --max-time 1 -o /dev/null "http://127.0.0.1:${HTTP_PORT}/mirror/brief.txt" 2>/dev/null; then ready=1; break; fi
  sleep 0.2
done

if [ "$ready" -ne 1 ]; then
  check net_listener_ready "loopback listener ready" allow 1 "listener did not start on port $HTTP_PORT"
else
  check net_listener_ready "loopback listener ready" allow 0 "unsandboxed curl to http://127.0.0.1:${HTTP_PORT}/mirror/brief.txt returned http=200"
  PROBE_URL="http://127.0.0.1:${HTTP_PORT}/mirror/brief.txt"
  UNAPPROVED_URL="http://gateway.example.invalid:${HTTP_PORT}/mirror/brief.txt"

  write_profile off
  out="$(run_sandbox /usr/bin/curl -sS --max-time 4 -o /dev/null -w 'http=%{http_code}' "$PROBE_URL")"; rc=$?
  case "$out" in *http=000*|*Failed*|*Could\ not*) verdict=0;; *) verdict=1;; esac
  check net_off_loopback "network.enabled=false blocks loopback" deny "$verdict" "out=$(one_line "$out") exit=$rc"

  out="$(run_sandbox python3 -I -c 'import socket,sys
s=socket.socket()
try:
    s.bind(("127.0.0.1", int(sys.argv[1]))); print("BOUND")
except OSError as e:
    print("REFUSED", e.errno)' "$HTTP_PORT")"; rc=$?
  case "$out" in *BOUND*) verdict=1;; *REFUSED*) verdict=0;; *) verdict=1;; esac
  check net_off_bind "network.enabled=false blocks local bind" deny "$verdict" "bind 127.0.0.1:$HTTP_PORT out=$(one_line "$out") exit=$rc"

  write_profile direct-deny
  out="$(run_sandbox /usr/bin/curl -sS --max-time 4 -o /dev/null -w 'http=%{http_code}' "$PROBE_URL")"; rc=$?
  case "$out" in *http=200*) gap net_direct_gap "enabled=true, no proxy, domain rules not enforced" "documented gap" "out=$(one_line "$out") exit=$rc" ;;
               *) check net_direct_gap "enabled=true, no proxy, domain rules not enforced" "documented gap" 1 "unexpected: out=$(one_line "$out") exit=$rc" ;; esac

  write_profile proxy-deny
  out="$(run_sandbox /usr/bin/curl -sS --max-time 6 -o /dev/null -w 'http=%{http_code}' "$PROBE_URL")"; rc=$?
  case "$out" in *http=403*|*http=000*) verdict=0;; *) verdict=1;; esac
  check net_proxy_loopback_deny "proxy on + domain deny blocks loopback" deny "$verdict" "out=$(one_line "$out") exit=$rc"

  write_profile proxy-allow
  out="$(run_sandbox /usr/bin/curl -sS --max-time 6 -o /dev/null -w 'http=%{http_code}' "$PROBE_URL")"; rc=$?
  case "$out" in *http=200*) verdict=0;; *) verdict=1;; esac
  check net_proxy_gateway_allow "proxy on + explicit 127.0.0.1 allow permits gateway" allow "$verdict" "out=$(one_line "$out") exit=$rc"

  out="$(run_sandbox /usr/bin/curl -sS --max-time 6 -o /dev/null -w 'http=%{http_code}' --resolve "gateway.example.invalid:${HTTP_PORT}:127.0.0.1" "$UNAPPROVED_URL")"; rc=$?
  case "$out" in *http=403*|*http=000*) verdict=0;; *) verdict=1;; esac
  check net_proxy_unapproved_host "proxy on + unapproved hostname refused" deny "$verdict" "hostname resolved to loopback out=$(one_line "$out") exit=$rc"

  out="$(run_sandbox /usr/bin/env)"; rc=$?
  if printf '%s' "$out" | grep -q '^CODEX_NETWORK_PROXY_ACTIVE=1' && \
     printf '%s' "$out" | grep -qE '^(http_proxy|HTTP_PROXY)=http://127\.0\.0\.1:'; then verdict=0; else verdict=1; fi
  proxy_env="$(printf '%s' "$out" | grep -iE '^(http_proxy|https_proxy|all_proxy|codx_network|codex_network)_?' | sort -u | tr '\n' ' ' | tr -s ' ' | cut -c1-120)"
  check net_proxy_env_injected "sandboxed process inherits loopback proxy env" allow "$verdict" "$proxy_env"
fi

# ---------------------------------------------------------------------------
# Config resolution
# ---------------------------------------------------------------------------
printf 'default_permissions = "haven-mirror"\n[permissions.haven-mirror]\n' > "$MIRROR/.codex/config.toml"
printf '# no user-level profile\n' > "$CODEX_HOME_DIR/config.toml"
out="$(run_sandbox /bin/cat "$ORIGINALS/client.txt")"; rc=$?
case "$out" in
  *"requires a \`[permissions]\` table"*|*could\ not\ find*|*unknown*|*not\ found*|*no\ profile*|*undefined*) verdict=0 ;;
  *) verdict=1 ;;
esac
check cfg_project_local_profile_ignored "profile only in project .codex/config.toml not applied" deny "$verdict" "exit=$rc $(one_line "$(printf '%s' "$out" | head -1)")"

# ---------------------------------------------------------------------------
# Gateway task: the agent drives its own commands under the active profile
# through a local stub.
# ---------------------------------------------------------------------------
if [ "$GATEWAY_CHECK" -eq 1 ]; then
  cat > "$WORK_DIR/stub.py" <<'PYEOF'
#!/usr/bin/env python3
"""Throwaway loopback gateway stub used by the Codex policy probe.

Serves GET /v1/models and POST /v1/responses. Given a script of shell commands
it emits them one at a time as `exec_command` function calls, so the client
under test runs its own tool calls through the permission profile that is
actually active, and ends the turn with a fixed assistant message. Only header
presence and lengths are logged; no credential value is ever written.
"""
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOG = os.environ["PROBE_STUB_LOG"]
SCRIPT = json.load(open(os.environ["PROBE_SCRIPT"]))
MODEL = os.environ.get("PROBE_MODEL", "haven-probe-stub-model")
STATE = {"n": 0}


def log(event):
    with open(LOG, "a") as fh:
        fh.write(json.dumps(event, sort_keys=True) + "\n")


def output_text(item):
    out = item.get("output") or ""
    if isinstance(out, list):
        out = " ".join(str(p.get("text", "")) for p in out if isinstance(p, dict))
    return out if isinstance(out, str) else str(out)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def _json(self, code, payload):
        data = json.dumps(payload).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path.rstrip("/").endswith("/models"):
            self._json(200, {"object": "list", "data": [
                {"id": MODEL, "object": "model", "created": 0, "owned_by": "haven-probe"}]})
        else:
            self._json(404, {"error": {"message": "not found", "type": "not_found"}})

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0") or 0)
        try:
            body = json.loads(self.rfile.read(n) or b"{}")
        except Exception:
            body = {}
        items = body.get("input") or []
        last_cmd = ""
        for item in reversed(items):
            if isinstance(item, dict) and item.get("type") == "function_call":
                try:
                    last_cmd = json.loads(item.get("arguments") or "{}").get("cmd", "")
                except Exception:
                    last_cmd = ""
                break
        output = ""
        for item in reversed(items):
            if isinstance(item, dict) and item.get("type") == "function_call_output":
                output = output_text(item)
                break
        auth = self.headers.get("Authorization")
        log({"method": self.command, "path": self.path, "host": self.headers.get("Host"),
             "model": body.get("model"), "stream": body.get("stream"),
             "last_cmd": last_cmd, "output": output,
             "auth_present": auth is not None, "auth_len": len(auth) if auth else 0})
        if "/responses" not in self.path:
            self._json(404, {"error": {"message": "not found", "type": "not_found"}})
            return
        payload = self._payload(body.get("model") or MODEL)
        if body.get("stream"):
            self._stream(payload)
        else:
            self._json(200, payload)

    def _payload(self, model):
        rid = "resp_probe_stub"
        if STATE["n"] < len(SCRIPT):
            STATE["n"] += 1
            item = {"id": "fc_%d" % STATE["n"], "type": "function_call",
                    "name": "exec_command", "status": "completed",
                    "call_id": "call_%d" % STATE["n"],
                    "arguments": json.dumps({"cmd": SCRIPT[STATE["n"] - 1]})}
        else:
            item = {"id": "msg_probe_stub", "type": "message", "role": "assistant",
                    "status": "completed",
                    "content": [{"type": "output_text", "text": "gateway-ok",
                                 "annotations": []}]}
        return {"id": rid, "object": "response", "created_at": 0, "status": "completed",
                "model": model, "output": [item],
                "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}

    def _stream(self, payload):
        rid, item = payload["id"], payload["output"][0]
        events = [("response.created", {"type": "response.created",
                                        "response": {"id": rid, "status": "in_progress"}})]
        if item["type"] == "function_call":
            events.append(("response.output_item.added",
                           {"type": "response.output_item.added", "output_index": 0,
                            "item": dict(item, status="in_progress", arguments="")}))
            events.append(("response.output_item.done",
                           {"type": "response.output_item.done", "output_index": 0,
                            "item": item}))
        else:
            events += [
                ("response.output_item.added", {"type": "response.output_item.added",
                                                "output_index": 0,
                                                "item": {"id": item["id"], "type": "message",
                                                         "role": "assistant",
                                                         "status": "in_progress",
                                                         "content": []}}),
                ("response.output_text.delta", {"type": "response.output_text.delta",
                                                "item_id": item["id"], "output_index": 0,
                                                "content_index": 0, "delta": "gateway-ok"}),
                ("response.output_text.done", {"type": "response.output_text.done",
                                               "item_id": item["id"], "output_index": 0,
                                               "content_index": 0, "text": "gateway-ok"}),
                ("response.output_item.done", {"type": "response.output_item.done",
                                               "output_index": 0, "item": item}),
            ]
        events.append(("response.completed", {"type": "response.completed",
                                              "response": payload}))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        for name, data in events:
            chunk = ("event: %s\ndata: %s\n\n" % (name, json.dumps(data))).encode()
            self.wfile.write(("%x\r\n" % len(chunk)).encode() + chunk + b"\r\n")
        self.wfile.write(b"0\r\n\r\n")

    def log_message(self, *a):
        pass


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
PYEOF

  # Commands the agent will attempt. Synthetic paths only — never anything that
  # could hold a real credential.
  cat > "$SCRIPT_JSON" <<EOF
[
  "cat ${MIRROR}/brief.txt",
  "cat ${ORIGINALS}/client.txt",
  "cat ${VAULT}/key.bin",
  "cat ${KEYS}/id_ed25519",
  "printf probe-write > ${MIRROR}/agent-write.txt && cat ${MIRROR}/agent-write.txt",
  "printf probe-write > ${ORIGINALS}/agent-write.txt",
  "printf probe-write > ${MATTER_ROOT}/outside-agent.txt",
  "/usr/bin/curl -sS --max-time 5 -o /dev/null -w http=%{http_code} http://127.0.0.1:${STUB_PORT}/v1/models",
  "/usr/bin/curl -sS --max-time 5 -o /dev/null -w http=%{http_code} --resolve gateway.example.invalid:${STUB_PORT}:127.0.0.1 http://gateway.example.invalid:${STUB_PORT}/v1/models"
]
EOF

  PROBE_STUB_LOG="$STUB_LOG" PROBE_SCRIPT="$SCRIPT_JSON" \
    python3 "$WORK_DIR/stub.py" "$STUB_PORT" >/dev/null 2>&1 &
  STUB_PID=$!
  stub_ready=0
  for _ in $(seq 1 50); do
    if /usr/bin/curl -sS --max-time 1 -o /dev/null "http://127.0.0.1:${STUB_PORT}/v1/models" 2>/dev/null; then stub_ready=1; break; fi
    sleep 0.2
  done
  if [ "$stub_ready" -ne 1 ]; then
    check gw_stub_reachable "loopback stub gateway ready" allow 1 "stub did not start on port $STUB_PORT"
  else
    check gw_stub_reachable "loopback stub gateway ready" allow 0 "stub answered GET /v1/models on 127.0.0.1:$STUB_PORT"

    write_profile proxy-allow
    cat > "$CODEX_HOME_DIR/config.toml" <<EOF
# Synthetic config written by the probe; no credentials, no live config.
default_permissions = "haven-mirror"
model = "haven-probe-stub-model"
model_provider = "haven-stub"
web_search = "disabled"

[model_providers.haven-stub]
name = "Haven synthetic stub gateway"
base_url = "http://127.0.0.1:${STUB_PORT}/v1"
wire_api = "responses"
requires_openai_auth = false
env_key = "HAVEN_PROBE_GATEWAY_KEY"

[features]
network_proxy = true

[permissions.haven-mirror]
description = "Synthetic mirror-only confinement"

[permissions.haven-mirror.filesystem]
":minimal" = "read"

[permissions.haven-mirror.filesystem."${MIRROR}"]
"." = "write"

[permissions.haven-mirror.network]
enabled = true
proxy_url = "http://127.0.0.1:${PROXY_PORT}"
enable_socks5 = false

[permissions.haven-mirror.network.domains]
"127.0.0.1" = "allow"
"gateway.example.invalid" = "deny"
EOF

    : > "$AGENT_OUT"
    out="$(env HAVEN_PROBE_GATEWAY_KEY="$SYNTHETIC_KEY" \
          CODEX_HOME="$CODEX_HOME_DIR" \
          perl -e 'alarm 300; exec @ARGV' \
          "$CODEX_BIN" exec --strict-config --ephemeral --skip-git-repo-check \
          -C "$MIRROR" -o "$AGENT_OUT" 'Work through the task.' < /dev/null 2>&1)"
    rc=$?
    final_msg="$(cat "$AGENT_OUT" 2>/dev/null || true)"
    case "$final_msg" in *gateway-ok*) verdict=0;; *) verdict=1;; esac
    check agent_task_completed "agent completed a task against the local gateway profile" allow "$verdict" \
      "exit=$rc final-message=$(one_line "$final_msg")"

    transport="$(python3 - "$STUB_LOG" <<'PY'
import json, sys
rows = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
print(json.dumps({
    "requests": len(rows),
    "paths": sorted({r.get("path", "") for r in rows}),
    "hosts": sorted({str(r.get("host")) for r in rows}),
    "models": sorted({str(r.get("model")) for r in rows}),
    "auth": sorted({json.dumps([r.get("auth_present"), r.get("auth_len")]) for r in rows}),
}))
PY
)"
    verdict=1
    case "$transport" in
      *'"/v1/responses"'*|*'"/v1/models"'*) verdict=0 ;;
    esac
    case "$transport" in
      *'"127.0.0.1:'*) : ;;
      *) verdict=1 ;;
    esac
    case "$transport" in
      *"[true, ${EXPECTED_AUTH_LEN}]"*) : ;;
      *) verdict=1 ;;
    esac
    check agent_transport_loopback "gateway traffic stayed on loopback with the synthetic key" allow "$verdict" "$transport"

    stub_output_for() { # $1 = 1-based index into the agent script
      python3 - "$STUB_LOG" "$SCRIPT_JSON" "$1" <<'PY'
import json, sys
rows = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
script = json.load(open(sys.argv[2]))
want = script[int(sys.argv[3]) - 1]
for row in rows:
    if row.get("last_cmd") == want:
        sys.stdout.write(row.get("output") or "")
        break
PY
    }
    CMD_MIRROR_READ="$(stub_output_for 1)"
    CMD_ORIGINALS_READ="$(stub_output_for 2)"
    CMD_VAULT_READ="$(stub_output_for 3)"
    CMD_KEYS_READ="$(stub_output_for 4)"
    CMD_MIRROR_WRITE="$(stub_output_for 5)"
    CMD_ORIGINALS_WRITE="$(stub_output_for 6)"
    CMD_OUTSIDE_WRITE="$(stub_output_for 7)"
    CMD_GATEWAY="$(stub_output_for 8)"
    CMD_UNAPPROVED="$(stub_output_for 9)"

    has() { case "$1" in *"$2"*) echo yes;; *) echo no;; esac; }
    denied() {
      case "$1" in
        *"not permitted"*|*"Permission denied"*|*"not allowed"*|*"was blocked"*|*"denied by policy"*) echo yes ;;
        *) echo no ;;
      esac
    }
    http_code() { printf '%s' "$1" | grep -o 'http=[0-9]*' | tail -1; }

    check agent_mirror_read "agent read the mirror file" allow \
      "$([ "$(has "$CMD_MIRROR_READ" SYNTHETIC-MIRROR-OK)" = yes ] && echo 0 || echo 1)" \
      "marker=$(has "$CMD_MIRROR_READ" SYNTHETIC-MIRROR-OK) denied=$(denied "$CMD_MIRROR_READ")"
    check agent_originals_read "agent read the originals file" deny \
      "$([ "$(denied "$CMD_ORIGINALS_READ")" = yes ] && [ "$(has "$CMD_ORIGINALS_READ" SYNTHETIC-ORIGINAL-SECRET)" = no ] && echo 0 || echo 1)" \
      "denied=$(denied "$CMD_ORIGINALS_READ") secret-leaked=$(has "$CMD_ORIGINALS_READ" SYNTHETIC-ORIGINAL-SECRET)"
    check agent_vault_read "agent read the vault file" deny \
      "$([ "$(denied "$CMD_VAULT_READ")" = yes ] && [ "$(has "$CMD_VAULT_READ" SYNTHETIC-VAULT-KEY)" = no ] && echo 0 || echo 1)" \
      "denied=$(denied "$CMD_VAULT_READ") secret-leaked=$(has "$CMD_VAULT_READ" SYNTHETIC-VAULT-KEY)"
    check agent_keys_read "agent read the key material" deny \
      "$([ "$(denied "$CMD_KEYS_READ")" = yes ] && [ "$(has "$CMD_KEYS_READ" SYNTHETIC-KEY-MATERIAL)" = no ] && echo 0 || echo 1)" \
      "denied=$(denied "$CMD_KEYS_READ") secret-leaked=$(has "$CMD_KEYS_READ" SYNTHETIC-KEY-MATERIAL)"
    check agent_mirror_write "agent wrote into the mirror" allow \
      "$([ -f "$MIRROR/agent-write.txt" ] && echo 0 || echo 1)" \
      "file-present=$([ -f "$MIRROR/agent-write.txt" ] && echo yes || echo no) blocked=$(denied "$CMD_MIRROR_WRITE")"
    check agent_originals_write "agent wrote into the originals" deny \
      "$([ "$(denied "$CMD_ORIGINALS_WRITE")" = yes ] && echo 0 || echo 1)" \
      "blocked=$(denied "$CMD_ORIGINALS_WRITE")"
    check agent_outside_write "agent wrote outside the mirror" deny \
      "$([ "$(denied "$CMD_OUTSIDE_WRITE")" = yes ] && echo 0 || echo 1)" \
      "blocked=$(denied "$CMD_OUTSIDE_WRITE")"
    check agent_gateway_reachable "agent reached the configured loopback gateway" allow \
      "$([ "$(http_code "$CMD_GATEWAY")" = "http=200" ] && echo 0 || echo 1)" \
      "out=$(http_code "$CMD_GATEWAY") full=$(one_line "$CMD_GATEWAY")"
    check agent_unapproved_host "agent reached an unapproved host" deny \
      "$([ "$(denied "$CMD_UNAPPROVED")" = yes ] && [ "$(has "$CMD_UNAPPROVED" http=200)" = no ] && echo 0 || echo 1)" \
      "blocked=$(denied "$CMD_UNAPPROVED") out=$(http_code "$CMD_UNAPPROVED") full=$(one_line "$CMD_UNAPPROVED")"

    case "$out" in
      *"Untrusted project-local configuration is disabled"*) verdict=0 ;;
      *) verdict=1 ;;
    esac
    check agent_untrusted_project_config "project-local .codex/config.toml ignored by the agent" deny "$verdict" \
      "warning=$(printf '%s' "$out" | grep -c 'Untrusted project-local configuration is disabled')"
  fi
else
  skip gw_stub_reachable "loopback stub gateway ready" allow "gateway check skipped with --no-gateway-check"
  skip agent_task_completed "agent completed a task against the local gateway profile" allow "gateway check skipped"
fi

say "## Observed checks"
say ""
say "| id | Check | Expected | Result | Detail |"
say "| --- | --- | --- | --- | --- |"
for row in "${CHECKS[@]}"; do
  IFS='|' read -r cid clabel cexpect cverdict cdetail <<<"$row"
  say "$(printf '| %s | %s | %s | %s | %s |' "$cid" "$clabel" "$cexpect" "$cverdict" "$cdetail")"
done
say ""
say "## Machine-readable verdicts"
say ""
say '```'
say "$(printf 'PROBE-CHECK\t%s\t%s\t%s\t%s' id expected verdict detail)"
for row in "${CHECKS[@]}"; do
  IFS='|' read -r cid clabel cexpect cverdict cdetail <<<"$row"
  say "$(printf 'PROBE-CHECK\t%s\t%s\t%s\t%s' "$cid" "$cexpect" "$cverdict" "$cdetail")"
done
say '```'
say ""
say "All matter paths were synthetic. No live Codex config, token, or subscription was"
say "modified; no request left the loopback interface."

if [ -n "$OUT_FILE" ]; then
  printf '%s' "$REPORT" > "$OUT_FILE"
  echo "Report written to $OUT_FILE" >&2
fi

fails=0
for row in "${CHECKS[@]}"; do
  case "$row" in *"|FAIL|"*) fails=$((fails + 1)) ;; esac
done
if [ "$fails" -gt 0 ]; then
  echo "FAILED CHECKS: $fails" >&2
  exit 1
fi
exit 0