# Hacienda v2 deployment and release contract

Parent: `hacienda-v2.md`. Covers SC1–SC5, S7, sensitivity tiers, and the
non-functional and pilot gates.

## Observable behavior

1. A signed installer configures the gateway as a user service and sets up
   supported Claude and Codex clients for the mirror and local gateway. It
   verifies effective configuration at launch and restores prior settings on
   uninstall. GUI operation needs no shell wrapper.
2. Standard matters use the configured firm provider with pseudonymized
   traffic. Restricted matters require steward review before first egress.
   Local-only matters have no cloud inference route and use a self-hosted
   endpoint only.
3. Offline detection and OCR bundles are pinned by hash and verified at
   startup. No runtime model download is required. Telemetry is off by
   default; the only allowed network traffic is the configured provider and
   an optional signed update check.
4. On a reference macOS and Windows workstation, scripted legal tasks complete
   while no seeded canary byte appears in captured outbound traffic. A Word
   deliverable retains expected structure after apply. Per-type detection
   results and performance measurements are published with the release.
5. Customer material says pseudonymization, explains residual narrative and
   detector risk, and is reviewed by counsel before publication. Provider
   agreements, region, retention terms, and the product license are recorded
   before external distribution.

## Release evidence

- Complete streamed Claude and Codex sessions, including tool calls and
  follow-ups, in both languages and mixed matters.
- Canary, detection, extraction, security, Word round-trip, performance, and
  pilot audit reports tied to a build and reference machine.
- No open security finding and no unexplained pilot leak. The numerical recall
  and performance thresholds are set from measured Phase 0 and Phase 3 data,
  not invented in advance.

## Exclusions

This release is local-first and single-machine. A multi-tenant cloud service,
unmanaged agent frameworks, and claims of anonymization are outside scope.
