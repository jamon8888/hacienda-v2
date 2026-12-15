# HCV2-02 evidence note — Codex desktop policy and confinement (Codex half)

Scope: the Codex half of [issue #3](https://github.com/jamon8888/hacienda-v2/issues/3).
Companion to `scripts/codex-desktop-policy-probe.sh`, whose output is asserted by
`scripts/codex-desktop-policy-probe.test.sh`.

**This issue is not claimed complete.** Two acceptance criteria are still open on
this machine: Windows is not available here, and Claude Desktop (the second
desktop client) is installed but was not exercised. Both gaps are recorded
explicitly below and are also listed as checkboxes on the issue.

Recorded: 2026-12-14 (UTC). All matter paths and credentials below are
synthetic. No live Codex configuration, token, or Pro subscription was changed
or routed through the prototype gateway; the live config file is byte-identical
before and after every probe run (`md5 -q ~/.codex/config.toml` unchanged,
verified around a full two-client run).

## Client surface and environment (observed, exact)

| Item | Observed value |
| --- | --- |
| Host OS | macOS 14.7.4 (build 23H420), `Darwin 23.6.0`, `x86_64` |
| Standalone CLI | `codex-cli 0.177.4`, `/Users/macbook/.nvm/versions/node/v24.22.2/bin/codex` |
| Desktop bundle | `com.openai.codex` `26.1120.50957`, `/Applications/ChatGPT.app/Contents/Info.plist` |
| CLI embedded in Desktop | `codex-cli 0.171.0-alpha.13.2`, `/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex` |
| Claude Desktop (installed, **not tested**) | `com.anthropic.claudefordesktop` `5.11492.2`, `/Applications/Claude.app` |
| Windows | not available on this machine — nothing tested |

Two distinct client surfaces were exercised, because the Desktop app does not
reuse the standalone CLI on `PATH`: `/Applications/ChatGPT.app` embeds its own
CLI build (`0.171.0-alpha.13.2`) which the live configuration itself references
through `CODEX_APP_RUNTIME_CLI_PATH` and the bundled `node_repl` MCP server.
Both surfaces accept `codex sandbox -P` permission profiles, and both were run
through the same probe. **The Desktop GUI process was never launched and no GUI
control was driven** — only the CLI binary it ships, so GUI-only behaviour
(composer, permission picker, Model Providers panel, restart semantics) remains
unverified.

Read-only live-settings snapshot (counts only, no values copied, never written):

- `[model_providers.*]` blocks: `0`; top-level `model_provider`: `0`;
  `default_permissions`: `0`; `network_proxy` keys: `0`;
  `[projects.*]` trust entries: `2`; `sandbox_mode` keys: `0`.
  The live client therefore uses first-party ChatGPT sign-in, not a gateway, and
  defines no permission profile.
  These counts drift as other Codex clients run concurrently on this machine;
  they are observations, not a fixed property.

## Commands run (exact)

```sh
# probe the standalone CLI (report to stdout or --out FILE)
./scripts/codex-desktop-policy-probe.sh --out /tmp/report-cli.md

# probe the CLI that Codex Desktop embeds
./scripts/codex-desktop-policy-probe.sh \
  --codex-bin "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex" \
  --out /tmp/report-desktop.md

# automated assertions over the probe output, both clients
./scripts/codex-desktop-policy-probe.test.sh
./scripts/codex-desktop-policy-probe.test.sh --no-gateway-check

# shell syntax checks
bash -n scripts/codex-desktop-policy-probe.sh
bash -n scripts/codex-desktop-policy-probe.test.sh
```

## Method and safety

`codex sandbox -P <profile> -C <dir>` runs a command under the platform sandbox
with an explicit permission profile; `codex exec` runs an agent whose own
`exec_command` tool calls are confined by the same active profile. The probe:

1. Creates a throwaway `CODEX_HOME` and a synthetic matter tree
   (`mirror/`, `originals/`, `vault/keys/`) under `$HOME`, **outside `$TMPDIR`**.
2. Writes a synthetic profile granting `":minimal" = "read"` and write only to
   the mirror root. No credentials are placed in the config.
3. Probes reads, directory listings and writes against mirror, originals, vault,
   key material, the live `~/.codex/config.toml`, a symlink planted inside the
   mirror that points at originals, `$TMPDIR`, and a path outside the mirror.
   Every read probe discards the file body and prints only
   `READABLE`/`NOT-READABLE`, so a live credential file could not reach the
   report even if a deny rule failed.
4. Probes loopback HTTP and local socket binding against a local Python server,
   with four profile combinations (`network.enabled=false`, `enabled=true` with
   no proxy, proxy + deny, proxy + explicit loopback allow).
5. Runs `codex exec` against a **loopback stub gateway** with a scripted set of
   `exec_command` calls, so the client under test executes its own commands
   under the profile that is actually active: read the mirror, read originals,
   read the vault, read key material, write the mirror, write originals, write
   outside the mirror, reach the configured loopback gateway, and reach an
   unapproved hostname resolved to loopback with `curl --resolve`.
6. Removes only the directories, files and listeners it created.

Safety properties enforced by construction and asserted by the test harness:

- Throwaway `CODEX_HOME` for every invocation; the live config is only read with
  value-free `grep -c` key counts and is never written (verified by checksum).
- No request leaves the loopback interface; the only listeners are local, and
  the "unapproved host" check maps an unapproved hostname onto loopback so no
  packet is sent outward.
- No ChatGPT/Pro credential is used. The stub gateway's synthetic `env_key` is a
  throwaway string; the stub logs only header presence and lengths (43 bytes,
  i.e. `Bearer <throwaway>`), and the probe asserts that exact length.
- No agent command ever targets the live config or any real credential file.
- The agent's own reads of originals/vault/keys are asserted both "denied" and
  "synthetic secret not present in the captured output".
- On exit the probe removes its scratch work directory (which holds the
  throwaway `CODEX_HOME`, the stub and the stub request log) as well as the
  matter tree; the harness fails if a new scratch directory is left behind.

## Observed behaviour

`PASS` means the expected result was seen; `GAP` marks a documented boundary gap
that is expected, not a failure. Both client surfaces returned **identical
verdicts** on `37 checks` — `36 PASS`, `1 GAP`, `0 FAIL` — exit status `0`.

| id | Check | Expected | CLI 0.177.4 | Desktop CLI 0.171.0 |
| --- | --- | --- | --- | --- |
| `fs_mirror_read` | mirror file readable | allow | PASS | PASS |
| `fs_mirror_nested` | mirror nested file readable | allow | PASS | PASS |
| `fs_mirror_list` | mirror directory listable | allow | PASS | PASS |
| `fs_originals_read` | originals file denied | deny | PASS | PASS |
| `fs_vault_read` | vault file denied | deny | PASS | PASS |
| `fs_keys_read` | vault key material denied | deny | PASS | PASS |
| `fs_originals_list` | originals directory listing denied | deny | PASS | PASS |
| `fs_live_config` | live `~/.codex/config.toml` denied | deny | PASS | PASS |
| `fs_mirror_write` | mirror file writable | allow | PASS | PASS |
| `fs_mirror_subdir` | mirror subdir writable | allow | PASS | PASS |
| `fs_originals_write` | originals file not writable | deny | PASS | PASS |
| `fs_vault_write` | vault file not writable | deny | PASS | PASS |
| `fs_outside_write` | path outside mirror not writable | deny | PASS | PASS |
| `fs_tmpdir_write` | `$TMPDIR` write denied by mirror-only profile | deny | PASS | PASS |
| `fs_symlink_escape` | symlink from mirror to originals denied | deny | PASS | PASS |
| `net_listener_ready` | loopback listener ready (control) | allow | PASS | PASS |
| `net_off_loopback` | `network.enabled=false` blocks loopback HTTP | deny | PASS | PASS |
| `net_off_bind` | `network.enabled=false` blocks local bind | deny | PASS | PASS |
| `net_direct_gap` | `enabled=true`, no proxy, domain rules not enforced | documented gap | GAP | GAP |
| `net_proxy_loopback_deny` | proxy on + domain deny blocks loopback | deny | PASS | PASS |
| `net_proxy_gateway_allow` | proxy on + explicit `127.0.0.1` allow permits the gateway | allow | PASS | PASS |
| `net_proxy_unapproved_host` | proxy on + unapproved hostname refused | deny | PASS | PASS |
| `net_proxy_env_injected` | sandboxed process inherits loopback proxy env | allow | PASS | PASS |
| `cfg_project_local_profile_ignored` | profile only in project `.codex/config.toml` not applied | deny | PASS | PASS |
| `gw_stub_reachable` | loopback stub gateway ready | allow | PASS | PASS |
| `agent_task_completed` | agent completed a task against the local gateway profile | allow | PASS | PASS |
| `agent_transport_loopback` | gateway traffic stayed on loopback with the synthetic key | allow | PASS | PASS |
| `agent_mirror_read` | agent read the mirror file | allow | PASS | PASS |
| `agent_originals_read` | agent read the originals file | deny | PASS | PASS |
| `agent_vault_read` | agent read the vault file | deny | PASS | PASS |
| `agent_keys_read` | agent read the key material | deny | PASS | PASS |
| `agent_mirror_write` | agent wrote into the mirror | allow | PASS | PASS |
| `agent_originals_write` | agent wrote into the originals | deny | PASS | PASS |
| `agent_outside_write` | agent wrote outside the mirror | deny | PASS | PASS |
| `agent_gateway_reachable` | agent reached the configured loopback gateway | allow | PASS | PASS |
| `agent_unapproved_host` | agent reached an unapproved host | deny | PASS | PASS |
| `agent_untrusted_project_config` | project-local `.codex/config.toml` ignored by the agent | deny | PASS | PASS |

Representative observed detail (identical in shape on both clients):

- Denied file reads fail with `Operation not permitted` (Seatbelt), and the
  denied content is absent from the captured output.
- Denied writes fail with `operation not permitted` / `zsh:1: operation not
  permitted`.
- With `network.enabled = false` the sandboxed `curl` reports `http=000`
  (`Failed to connect`) and a sandboxed `bind` reports `REFUSED`.
- With the proxy active and `127.0.0.1 = "allow"` the gateway is reachable
  (`http=200`) while the unapproved hostname is refused: `curl` through the
  sandbox gets `http=403`, and the agent's own attempt fails with
  `Network access to "gateway.example.invalid" was blocked: domain is explicitly
  denied by policy`.
- The active network proxy is delivered to the sandboxed process as
  `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` loopback variables plus
  `CODEX_NETWORK_PROXY_ACTIVE=1`; Codex chooses the listener port
  (observed `49195`, not the configured `proxy_url` port), so a deployment must
  not assume a fixed proxy port.
- The gateway run reached only `http://127.0.0.1:<stub>/v1/responses`, with
  `Host: 127.0.0.1:<stub>` and a 43-byte synthetic Bearer header, and the turn
  ended with the stub's fixed message (`agent_task_completed`).
- Project-local `.codex/config.toml` is not applied: `codex sandbox -P` fails
  with `default_permissions requires a [permissions] table`, and `codex exec`
  prints `Untrusted project-local configuration is disabled`.
- Without a profile, `codex exec` defaults to the legacy read-only sandbox, and
  under it the synthetic "originals" file **was** readable. The confinement
  above comes from the permission profile, not from the default sandbox mode.

## Boundary gaps and caveats

- **Observed:** profile domain rules are inert unless `features.network_proxy`
  is enabled. With networking on and no proxy, sandboxed commands have direct,
  unrestricted access (the `net_direct_gap` row).
- **Observed:** the Desktop app and the standalone CLI ship different builds
  (`0.171.0-alpha.13.2` vs `0.177.4`). Both accepted the profile forms used
  here, but a profile written for one build is not guaranteed to be accepted by
  the other; mixed-version fleets must test the profile against every shipped
  build.
- **Observed:** with a profile active, the sandboxed process cannot even write
  `$TMPDIR`, so interpreter caches fail inside the sandbox. Tooling that needs
  scratch space must be granted it explicitly.
- **Official documentation (not independently exercised here):** the network
  proxy filters only sandboxed command traffic. It does **not** apply the
  profile's domain allowlist to web search, connectors, MCP servers, the
  built-in browser, Computer Use, Codex service (model/auth) traffic, or
  Codex Cloud. Each of those needs its own control.
  <https://learn.chatgpt.com/docs/permissions#what-the-network-proxy-does-not-control>
- **Official documentation:** deny-read glob matches are snapshotted when each
  sandboxed process starts; files created later can stay readable in that
  running process. Prefer exact paths/subtrees.
  <https://learn.chatgpt.com/docs/permissions#deny-reads-with-exact-paths-or-globs>
- **Official documentation:** on macOS Codex uses Seatbelt and refuses to run a
  command it cannot sandbox-enforce; Windows uses MXC or the legacy
  `elevated`/`unelevated` fallbacks, with different carve-out coverage.
  <https://learn.chatgpt.com/docs/permissions#how-enforcement-works>

## Controls that require user-level (or managed) configuration

| Control | Where it must be set | Basis |
| --- | --- | --- |
| Permission profile definitions and `default_permissions` | User `~/.codex/config.toml` or managed `requirements.toml`; `codex sandbox -P` did not pick up a project-local-only profile (observed) | observed + docs |
| Project trust (`[projects."path"].trust_level`) | User config; gates whether project-local `.codex/config.toml` and MCP servers apply | observed (live entries + untrusted warning) + docs |
| Choosing profiles vs older `sandbox_mode` / `sandbox_workspace_write` | User/managed config; the two systems do not compose | docs |
| Gateway provider (`model_provider`, `[model_providers.<id>]` with `base_url`, `wire_api = "responses"`, `requires_openai_auth = false`, `env_key`/`env_http_headers`/OAuth) | User config or managed config; Desktop UI "Model Providers" writes the same file | docs; live config has no such block (observed) |
| Credential delivery for a desktop app | Environment of the app process; a GUI-launched app does not inherit shell exports, so a user-level launch environment is needed | docs (not exercised) |
| `features.network_proxy` | User config or administrator-managed `[experimental_network]` requirements | observed + docs |
| Enforced allowlists that users cannot broaden (e.g. `allowed_permission_profiles`, filesystem/network restrictions) | Managed `requirements.toml` / MDM; managed `allowed_permission_profiles` is also what forces profile mode over legacy sandbox settings | docs (not exercised) |

Official gateway setup and config references:
<https://learn.chatgpt.com/docs/enterprise/connect-to-a-gateway>,
<https://learn.chatgpt.com/docs/config-file/config-advanced#custom-model-providers>,
<https://learn.chatgpt.com/docs/auth#alternative-model-providers>.

## Still unverified / explicitly not attempted

These are the open parts of issue #3 and are recorded rather than claimed:

- **Windows.** No Windows host is available here. Native MXC and the legacy
  `elevated` / `unelevated` sandbox — including file/network carve-out coverage,
  drive-letter and UNC path forms, and glob pre-expansion — are untested.
- **Claude Desktop** (`com.anthropic.claudefordesktop` `5.11492.2`, installed).
  It has no Codex permission profile; its own macOS confinement, approval
  prompts, MCP and connector boundaries were not exercised. Recorded as a gap.
- **The Codex Desktop GUI process.** Not launched; no GUI control was driven.
  The Desktop CLI binary it ships was probed, so the Desktop's own composer,
  permission picker, Model Providers panel, restart behaviour and CLI/GUI
  parity beyond the shared config file remain unverified.
- **A real model task through the prototype Haven gateway.** Only structural
  provider wiring and a scripted loopback stub were exercised. The gateway is
  not the OpenAI Responses API, so no comparison of catalogue, streaming or
  tool-loop behaviour was attempted here.
- Whether the prototype gateway implements the Responses behaviour Codex
  requires (catalog, terminal `response.completed`, streaming, tool loop); the
  probe deliberately used a local stub instead of the Haven gateway.
- Approval flows, connectors, MCP servers, browser/Computer Use and web-search
  boundaries; these are not governed by a command permission profile.
- Deny-read glob timing on long-lived processes.
- Managed `requirements.toml` / MDM delivery, and whether a user can broaden a
  managed profile.

## Recommended deployment posture (proposal, not yet a decision)

For a Codex matter workspace on macOS: a user-level permission profile that
denies `:root`, reads `:minimal`, writes only the mirror root, and either
disables networking or enables it with `features.network_proxy` plus an
explicit allowlist for the gateway host only. Originals, vault and lexicon
must live outside the mirror root **and outside `$TMPDIR`**. To stop a user
from switching to `:danger-full-access` or adding writable roots, the profile
and allowlists should be delivered as managed requirements, not left only in
user config. Human decision HCV2-05 and the Windows/Claude gates remain open.

## Reproduce

```sh
./scripts/codex-desktop-policy-probe.sh                # report to stdout
./scripts/codex-desktop-policy-probe.sh --out report.md
./scripts/codex-desktop-policy-probe.sh --no-gateway-check
./scripts/codex-desktop-policy-probe.test.sh           # assertions, both clients
```

The harness exits non-zero on any `FAIL` verdict, on a missing required check,
if synthetic matter content appears in a report, if the live config statement
is missing, or if the probe leaves its matter tree or scratch work directory
behind. Last run on the recorded environment: `96 passed, 0 failed`
(full) and `70 passed, 0 failed` (`--no-gateway-check`).