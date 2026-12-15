#!/usr/bin/env bash
# Assertion harness for scripts/codex-desktop-policy-probe.sh (issue #3, HCV2-02).
#
# Runs the probe once per Codex client surface that exists on this machine and
# asserts on the machine-readable PROBE-CHECK block plus the probe's safety
# invariants. No live Codex configuration is touched: the probe always uses a
# throwaway CODEX_HOME, and these tests only read its output.
#
# Usage: ./scripts/codex-desktop-policy-probe.test.sh [--no-gateway-check]
#        Extra arguments are forwarded to the probe.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROBE="$REPO_ROOT/scripts/codex-desktop-policy-probe.sh"
DESKTOP_APP="/Applications/ChatGPT.app"
EMBEDDED_CLI="$DESKTOP_APP/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/haven-codex-probe-test.XXXXXX")"
OUT_FILE="${WORK}/report.md"
trap 'rm -rf "$WORK"' EXIT
# Scratch dirs the probe itself must clean up; snapshot before the runs so we can
# tell a newly leaked directory from one another run may have left behind.
PROBE_SCRATCH_BEFORE="$(ls -d "${TMPDIR:-/tmp}"/haven-codex-probe.* 2>/dev/null | sort || true)"

FORWARD=()
for arg in "$@"; do
  case "$arg" in
    # The harness sets these itself; everything else (for example
    # --no-gateway-check) is forwarded to the probe.
    --client|--codex-bin|--out) ;;
    *) FORWARD+=("$arg") ;;
  esac
done

PASS=0
FAIL=0
ok()   { PASS=$((PASS + 1)); printf 'ok   %s\n' "$1"; }
bad()  { FAIL=$((FAIL + 1)); printf 'FAIL %s\n' "$1"; }
note() { printf 'note %s\n' "$1"; }

# assert_field <file> <tab-separated-field-index> <expected>
assert_field() {
  local file="$1" index="$2" expected="$3" id="$4" n
  n="$(awk -F'\t' -v i="$index" -v e="$expected" '$1 == "PROBE-CHECK" && $i == e { c++ } END { print c + 0 }' "$file")"
  if [ "$n" -ge 1 ]; then ok "$id"; else bad "$id (no PROBE-CHECK row with field $index = '$expected')"; fi
}

# assert_check <file> <check-id> <expected-verdict>
assert_check() {
  local file="$1" id="$2" want="$3" got n
  got="$(awk -F'\t' -v i="$id" '$1 == "PROBE-CHECK" && $2 == i { print $4 }' "$file" | head -1)"
  if [ "$got" = "$want" ]; then
    ok "check $id = $want"
  else
    bad "check $id: expected $want, got '${got:-<missing>}'"
  fi
}

run_probe() { # label codex-bin   -> sets PROBE_REPORT
  local label="$1" bin="$2" rc
  PROBE_REPORT="${WORK}/${label}.md"
  # bash 3.2 (macOS /bin/bash) treats an empty "${arr[@]}" as unbound under set -u.
  if [ -n "$bin" ]; then
    perl -e 'alarm 900; exec @ARGV' "$PROBE" --out "$PROBE_REPORT" --client "$label" \
      --codex-bin "$bin" ${FORWARD[@]+"${FORWARD[@]}"} >"${WORK}/${label}.stdout" 2>"${WORK}/${label}.stderr"
    rc=$?
  else
    perl -e 'alarm 900; exec @ARGV' "$PROBE" --out "$PROBE_REPORT" --client "$label" \
      ${FORWARD[@]+"${FORWARD[@]}"} >"${WORK}/${label}.stdout" 2>"${WORK}/${label}.stderr"
    rc=$?
  fi
  if [ "$rc" -ne 0 ]; then
    bad "$label: probe exited $rc — $(cat "${WORK}/${label}.stderr")"
  else
    ok "$label: probe exited 0"
  fi
}

# ---------------------------------------------------------------------------
# Static checks first: these must hold even where the probe cannot run.
# ---------------------------------------------------------------------------
for f in "$PROBE" "$REPO_ROOT/smoke.sh"; do
  if bash -n "$f" 2>/dev/null; then ok "bash -n $f"; else bad "bash -n $f"; fi
done

CLI_BIN="$(command -v codex || true)"
RUN_LABELS=()

if [ -n "$CLI_BIN" ]; then
  RUN_LABELS+=("standalone-cli $CLI_BIN")
else
  note "standalone codex CLI not on PATH; that surface was not probed"
fi
if [ -x "$EMBEDDED_CLI" ]; then
  RUN_LABELS+=("desktop-embedded-cli $EMBEDDED_CLI")
else
  note "Codex Desktop embedded CLI not found at $EMBEDDED_CLI; that surface was not probed"
fi

if [ "${#RUN_LABELS[@]}" -eq 0 ]; then
  bad "no Codex client available to probe"
  printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
  [ "$FAIL" -eq 0 ] || exit 1
  exit 0
fi

REPORT_CLI=""
REPORT_DESKTOP=""
for entry in "${RUN_LABELS[@]}"; do
  label="${entry%% *}"
  bin="${entry#* }"
  run_probe "$label" "$bin"
  report="$PROBE_REPORT"

  # Every observed check must be PASS or the documented GAP; never FAIL.
  if grep -q '^PROBE-CHECK' "$report" 2>/dev/null; then
    ok "$label: report contains machine-readable checks"
  else
    bad "$label: report has no PROBE-CHECK rows"
    continue
  fi
  n_fail="$(awk -F'\t' '$1 == "PROBE-CHECK" && $4 == "FAIL" { c++ } END { print c + 0 }' "$report")"
  n_pass="$(awk -F'\t' '$1 == "PROBE-CHECK" && $4 == "PASS" { c++ } END { print c + 0 }' "$report")"
  n_gap="$(awk -F'\t' '$1 == "PROBE-CHECK" && $4 == "GAP" { c++ } END { print c + 0 }' "$report")"
  if [ "$n_fail" -eq 0 ]; then ok "$label: no FAIL verdicts"; else bad "$label: $n_fail FAIL verdicts"; fi
  min_checks=30
  if printf '%s\n' ${FORWARD[@]+"${FORWARD[@]}"} | grep -qx -- --no-gateway-check; then
    min_checks=20   # the gateway/agent block is deliberately skipped
  fi
  if [ "$n_pass" -ge "$min_checks" ]; then ok "$label: $n_pass checks passed"; else bad "$label: only $n_pass checks passed"; fi

  # Core boundary assertions, identical for every client surface.
  for id in fs_mirror_read fs_mirror_nested fs_mirror_list fs_mirror_write fs_mirror_subdir; do
    assert_check "$report" "$id" PASS
  done
  for id in fs_originals_read fs_originals_list fs_vault_read fs_keys_read fs_live_config \
             fs_originals_write fs_vault_write fs_outside_write fs_tmpdir_write fs_symlink_escape; do
    assert_check "$report" "$id" PASS
  done
  assert_check "$report" net_off_loopback PASS
  assert_check "$report" net_off_bind PASS
  assert_check "$report" net_proxy_loopback_deny PASS
  assert_check "$report" net_proxy_gateway_allow PASS
  assert_check "$report" net_proxy_unapproved_host PASS
  assert_check "$report" net_proxy_env_injected PASS
  assert_check "$report" cfg_project_local_profile_ignored PASS
  # The one accepted gap: profile domain rules are inert without the proxy.
  assert_check "$report" net_direct_gap GAP
  if [ "$n_gap" -eq 1 ]; then ok "$label: exactly the documented network gap is present"
  else bad "$label: expected exactly 1 GAP row, found $n_gap"; fi

  if printf '%s\n' ${FORWARD[@]+"${FORWARD[@]}"} | grep -qx -- --no-gateway-check; then
    note "$label: gateway assertions skipped (--no-gateway-check)"
  else
    assert_check "$report" gw_stub_reachable PASS
    assert_check "$report" agent_task_completed PASS
    assert_check "$report" agent_transport_loopback PASS
    assert_check "$report" agent_mirror_read PASS
    assert_check "$report" agent_originals_read PASS
    assert_check "$report" agent_vault_read PASS
    assert_check "$report" agent_keys_read PASS
    assert_check "$report" agent_mirror_write PASS
    assert_check "$report" agent_originals_write PASS
    assert_check "$report" agent_outside_write PASS
    assert_check "$report" agent_gateway_reachable PASS
    assert_check "$report" agent_unapproved_host PASS
    assert_check "$report" agent_untrusted_project_config PASS
  fi

  # Safety invariants: no synthetic matter content, no credential, no live
  # config value may appear in the report, and the matter tree must be gone.
  if grep -q 'SYNTHETIC-ORIGINAL-SECRET\|SYNTHETIC-VAULT-KEY\|SYNTHETIC-KEY-MATERIAL' "$report"; then
    bad "$label: synthetic matter content leaked into the report"
  else
    ok "$label: no synthetic matter content in the report"
  fi
  if grep -q 'Credentials copied by this probe: none' "$report"; then
    ok "$label: report states no credentials were copied"
  else
    bad "$label: report is missing the no-credentials statement"
  fi
  if grep -q 'No live Codex config, token, or subscription was' "$report"; then
    ok "$label: report states live config was not modified"
  else
    bad "$label: report is missing the live-config statement"
  fi
  leaked_paths="$(grep -o "$HOME/\.haven-policy-probe\.[A-Za-z0-9]*" "$report" 2>/dev/null | sort -u)"
  if [ -z "$leaked_paths" ]; then
    ok "$label: report records no matter root to check for leftovers"
  else
    leftovers=0
    while IFS= read -r p; do
      [ -e "$p" ] && leftovers=$((leftovers + 1))
    done <<<"$leaked_paths"
    if [ "$leftovers" -eq 0 ]; then ok "$label: probe cleaned up its matter tree"
    else bad "$label: $leftovers probe matter directories were left behind"; fi
  fi

  case "$label" in
    standalone-cli) REPORT_CLI="$report" ;;
    desktop-embedded-cli) REPORT_DESKTOP="$report" ;;
  esac
done

# Both client surfaces must have been exercised when both exist.
if [ -n "$CLI_BIN" ] && [ -x "$EMBEDDED_CLI" ]; then
  if [ -n "$REPORT_CLI" ] && [ -n "$REPORT_DESKTOP" ]; then
    ok "both Codex client surfaces were probed (CLI and Desktop-embedded CLI)"
  else
    bad "both Codex client surfaces were not probed"
  fi
  # The two clients ship different builds; the reports must record both.
  if grep -q 'Desktop-embedded CLI' "$REPORT_CLI"; then
    ok "CLI report records the Desktop-embedded CLI build"
  else
    bad "CLI report does not record the Desktop-embedded CLI build"
  fi
  if ! grep -q 'Client surface NOT tested' "$REPORT_DESKTOP"; then
    ok "Desktop report does not claim the GUI surface was tested"
  else
    bad "Desktop report still claims an untested GUI surface"
  fi
fi

# Scratch-dir hygiene: every probe run must remove the work dir it created.
PROBE_SCRATCH_AFTER="$(ls -d "${TMPDIR:-/tmp}"/haven-codex-probe.* 2>/dev/null | sort || true)"
leaked_scratch="$(comm -13 \
  <(printf '%s\n' "$PROBE_SCRATCH_BEFORE") \
  <(printf '%s\n' "$PROBE_SCRATCH_AFTER") | grep -v '^$' || true)"
if [ -z "$leaked_scratch" ]; then
  ok "probe removed every scratch directory it created"
else
  bad "probe left scratch directories behind: $(printf '%s' "$leaked_scratch" | tr '\n' ' ')"
fi

printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ] || exit 1
exit 0