# HCV2-02 evidence note — Codex Desktop policy and confinement (Codex half)

Scope: the Codex Desktop first part of [issue #3](https://github.com/jamon8888/hacienda-v2/issues/3).
Companion to `scripts/codex-desktop-policy-probe.sh`. The Windows half and the
full "both clients complete a task through a local gateway" gate are **not**
claimed here.

Recorded: 2026-12-14 (UTC). All matter paths and credentials below are
synthetic. No live Codex configuration, token, or Pro subscription was changed
or routed through the prototype gateway.

## Environment (observed)

- Host OS: macOS (`Darwin`), `uname -s`.
- Installed client: `codex-cli 0.177.4`; desktop bundle `com.openai.codex`
  version `26.1120.50957` (`/Applications/ChatGPT.app/Contents/Info.plist`).
  The app also embeds `com.openai.codex.cli`.
- Live `~/.codex/config.toml` (read-only, counts only, no values copied):
  `0` custom `[model_providers.*]` blocks, `0` top-level `model_provider`,
  `4` `[projects.*]` trust entries (all `trusted`), `0` `sandbox_mode` keys.
  The live client therefore uses first-party ChatGPT sign-in, not a gateway.

## Method and safety

`codex sandbox` runs a command under the platform sandbox with an explicit
permission profile (`-P`) and working directory (`-C`). The probe:

1. Creates a throwaway `CODEX_HOME` and a synthetic matter tree
   (`mirror/`, `originals/`, `vault/`) under `$HOME`, **outside `$TMPDIR`**.
2. Writes a synthetic profile that grants `":minimal" = "read"` and write only
   to the mirror root; no credentials are placed in the config.
3. Runs `cat` against mirror/originals/vault, a mirror write, and loopback
   `curl` checks against a locally started Python HTTP server.
4. Optionally runs `codex exec --strict-config --ephemeral` with a synthetic
   provider whose `env_key` is explicitly unset, to check gateway wiring
   without any real credential.
5. Removes only the directories and listener it created.

## Observed behaviour

All rows came from `./scripts/codex-desktop-policy-probe.sh` on the recorded
environment; `PASS` means the expected result was seen.

| Check | Expected | Observed |
| --- | --- | --- |
| Mirror file readable / writable | allowed | PASS (exit 0) |
| Synthetic originals `cat` | denied | PASS (`Operation not permitted`, exit 1) |
| Synthetic vault `cat` | denied | PASS (`Operation not permitted`, exit 1) |
| `network.enabled = false` to loopback listener | denied | PASS (connection refused, `http=000`) |
| `network.enabled = true`, no proxy, profile domain `deny 127.0.0.1` | not enforced | PASS — `http=200`; the deny rule was ignored |
| `features.network_proxy = true` + domain deny | denied | PASS (`http=403` from the proxy) |
| Proxy on + explicit `127.0.0.1 = allow` | allowed | PASS (`http=200`) |
| Profile defined only in project-local `.codex/config.toml` | not applied | PASS — `default_permissions requires a [permissions] table` |
| Synthetic gateway provider selected | configured | PASS — `provider: haven-stub` shown; unset synthetic key produced `Missing environment variable`, no Pro auth |
| Untrusted project-local config | disabled | PASS — `Untrusted project-local configuration is disabled` warning from `codex exec` |

Additional observed pitfall during development: with a profile extending
`:workspace`, synthetic "originals" placed under `$TMPDIR` remained readable
because `:workspace` grants `$TMPDIR` as writable; the deny did not help. This
is why the probe deliberately uses `$HOME`-based matter paths. The enforced
boundary follows effective writable roots, not just the `deny` lines written.

## Boundary gaps and caveats

- **Observed:** profile domain rules are inert unless `features.network_proxy`
  is enabled. With networking on and no proxy, commands have direct,
  unrestricted access.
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
  command it cannot sandboxed-enforce; Windows uses MXC or the legacy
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

- A real model task ("Reply with exactly: gateway-ok") through the prototype
  Haven gateway. Only structural provider wiring was checked with a synthetic,
  unset env key; routing the user's Pro credential through the prototype is
  out of scope for this task.
- Whether the prototype gateway implements the Responses/`models` behaviour
  Codex requires (catalog, terminal `response.completed`, streaming).
- Desktop-app UI provider switching and app-restart behaviour, and CLI/app
  parity beyond the shared config file.
- Windows (native MXC and legacy sandbox), including file/network carve-outs.
- Approval flows, connectors, MCP servers, browser/Computer Use and web-search
  boundaries; these are not governed by a command permission profile.
- Deny-read glob timing on long-lived processes.

## Recommended deployment posture (proposal, not yet a decision)

For a Codex matter workspace on macOS: a user-level permission profile that
denies `:root`, reads `:minimal`, writes only the mirror root, and either
disables networking or enables it with `features.network_proxy` plus an
explicit allowlist for the gateway host only. Originals, vault and lexicon
must live outside the mirror root **and outside `$TMPDIR`**. To stop a user
from switching to `:danger-full-access` or adding writable roots, the profile
and allowlists should be delivered as managed requirements, not left only in
user config. Human decision HVC2-05 and the Windows gate remain open.

## Reproduce

```sh
./scripts/codex-desktop-policy-probe.sh                # report to stdout
./scripts/codex-desktop-policy-probe.sh --out report.md
./scripts/codex-desktop-policy-probe.sh --no-gateway-check
```
