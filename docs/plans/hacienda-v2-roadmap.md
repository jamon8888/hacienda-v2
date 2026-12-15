# Hacienda v2 delivery plan

Status: proposed implementation sequence. This plan uses **Hacienda** as the
product name. The complete contract is in `docs/specs/hacienda-v2.md`, with
focused contracts for the wire, mirror, human boundary, and release in the
same directory.

## Release rule

No pilot or release follows a build with an open security finding. A phase
closes only after its gate is demonstrated on a representative 16 GiB macOS or
Windows workstation. The release gate is zero seeded canary bytes in captured
provider traffic from complete Claude and Codex sessions, bilingual per-type
recall results, useful legal tasks, and Word round-trip fidelity. The numeric
performance and detector thresholds are set from Phase 0 measurements.

## Phase 0: prove the path and settle decisions

Capture real client sessions and replay them against a provider stub; measure
the current leakage and task-success baseline. Test desktop policy and process
separation on both operating systems. Spike Word round trips and benchmark
detector candidates on labeled bilingual text. Record human decisions on
deployment, tiers, date policy, model, dependency reuse, and license.

**Exit:** a full streamed tool-call session completes through a stub for each
client; outbound bytes are captured; risk, effort, and reference-machine
budgets are recorded. Open decisions have owners and decisions or explicit
blocking status.

## Phase 1: make the wire safe

Persist collision-safe matter placeholders. Make Messages and Responses
envelope-aware, streaming, tripwire-protected and fail closed. Keep opaque
fields untouched, provider keys away from the agent, and tools in
placeholder-space.

**Exit:** golden sessions complete with intact IDs, headers, tool calls,
continuation, and SSE terminal events; seeded originals are blocked before
forwarding and errors contain no values.

## Phase 2: make the folder safe

Build an isolated mirror with pseudonymized paths, a persistent matter
lexicon, incremental ingest and quarantine. Add extraction of native text,
Office, PDF/OCR, email and metadata, plus withheld stubs for images.

**Exit:** the agent account can reach only the mirror, known lexicon entities
are replaced throughout content and paths, and an uncertain document is absent
until a steward clears it.

## Phase 3: prove detection and the human boundary

Improve French and English structured rules and evaluated neural ingest.
Provide per-document review and unlock, display-only restoration, and an
approved Word apply action that creates a new file.

**Exit:** per-type recall and precision are published; every new miss is a
regression case; altered tokens are refused; Word fixtures retain structure.

## Phase 4: harden and package

Move keys and credentials into the trusted zone, key the audit chain, harden
local surfaces and logs, enforce sensitivity tiers, and ship managed desktop
configuration with verified offline bundles and signed installers. Retire the
search and fact paths that the mirror supersedes.

**Exit:** security probes fail closed on both platforms; uninstall restores
prior app configuration; the installed build uses no shell wrapper and no
runtime model download.

## Phase 5: pilot and release

Run the end-to-end canary suite and useful legal tasks on French, English and
mixed matters, then a steward-reviewed design-partner pilot. Counsel validates
customer claims and provider terms before release.

**Exit:** all success criteria SC1–SC5 and security requirements S1–S7 have
evidence; no unexplained pilot leak or open security finding remains.

## Work items and dependencies

Keys are stable plan identifiers; GitHub issues record the implementation and
native blocking links. A dependent item starts when all listed blockers close.
The umbrella [spec issue](https://github.com/jamon8888/hacienda-v2/issues/1)
contains all 21 work items as sub-issues.

| Key | Phase | Complete, verifiable slice | Blocked by | Trace |
| --- | --- | --- | --- | --- |
| [HCV2-01](https://github.com/jamon8888/hacienda-v2/issues/2) | 0 | Capture real client sessions and outbound canary bytes | None | SC1, R12–R15 |
| [HCV2-02](https://github.com/jamon8888/hacienda-v2/issues/3) | 0 | Prove desktop policy and agent file/network boundaries | None | R2, S1–S3, D1 |
| [HCV2-03](https://github.com/jamon8888/hacienda-v2/issues/4) | 0 | Compare Word round-trip approaches on firm-like fixtures | None | SC5, R23, D3 |
| [HCV2-04](https://github.com/jamon8888/hacienda-v2/issues/5) | 0 | Build labeled bilingual eval and benchmark detectors | None | SC4, D6, D7 |
| [HCV2-05](https://github.com/jamon8888/hacienda-v2/issues/6) | 0 | Resolve product policy and public license decisions | None | D4, D5, D8 |
| [HCV2-06](https://github.com/jamon8888/hacienda-v2/issues/7) | 1 | Persist collision-safe matter placeholders across restart | None | R24 |
| [HCV2-07](https://github.com/jamon8888/hacienda-v2/issues/8) | 1 | Stream safe Messages requests through the tripwire | 01, 06 | R12–R18, R20 |
| [HCV2-08](https://github.com/jamon8888/hacienda-v2/issues/9) | 1 | Stream Responses tool-call sessions and continuation | 01, 06, 07 | R12–R18 |
| [HCV2-09](https://github.com/jamon8888/hacienda-v2/issues/10) | 2 | Manage a matter lexicon and propagate aliases | 06 | R8–R11, SC3 |
| [HCV2-10](https://github.com/jamon8888/hacienda-v2/issues/11) | 2 | Open an isolated mirror of text and Word matter files | 02, 06, 09 | R1, R2, R4, R7 |
| [HCV2-11](https://github.com/jamon8888/hacienda-v2/issues/12) | 2 | Incrementally update and quarantine mirror documents | 10 | R3, R5 |
| [HCV2-12](https://github.com/jamon8888/hacienda-v2/issues/13) | 2 | Extract PDF/OCR and document metadata safely | 11 | R4, R5–R7 |
| [HCV2-13](https://github.com/jamon8888/hacienda-v2/issues/14) | 2 | Extract spreadsheet, presentation, email and HTML safely | 11 | R4, R6, R7 |
| [HCV2-14](https://github.com/jamon8888/hacienda-v2/issues/15) | 3 | Detect structured French and English identifiers | 04, 09 | SC4, R10, R17 |
| [HCV2-15](https://github.com/jamon8888/hacienda-v2/issues/16) | 3 | Evaluate and use neural ingest with coverage flags | 04, 11, 12, 13 | SC4, R5, R10 |
| [HCV2-16](https://github.com/jamon8888/hacienda-v2/issues/17) | 3 | Review and unlock one quarantined document | 11 | R21, R22 |
| [HCV2-17](https://github.com/jamon8888/hacienda-v2/issues/18) | 3 | Display restored text and apply a new Word deliverable | 03, 06, 08, 16 | SC5, R19, R23, R24 |
| [HCV2-18](https://github.com/jamon8888/hacienda-v2/issues/19) | 4 | Protect keys, audit records, local surfaces and logs | 02, 06, 07, 10 | S1–S6 |
| [HCV2-19](https://github.com/jamon8888/hacienda-v2/issues/20) | 4 | Install managed clients and enforce sensitivity tiers | 02, 05, 08, 10, 18 | D1, D4, S3, S7 |
| [HCV2-20](https://github.com/jamon8888/hacienda-v2/issues/21) | 4 | Remove legacy search and fact paths after mirror parity | 08, 10 | Scope |
| [HCV2-21](https://github.com/jamon8888/hacienda-v2/issues/22) | 5 | Pass bilingual canary, security and legal task gates | 12, 13, 14, 15, 17, 18, 19, 20 | SC1–SC5, S1–S7 |

`HCV2-05` is a human decision item. Other items can be prepared by agents, but
security and release gates need human review of evidence. A narrower item may
be split when a reference-machine run shows it exceeds one agent session.
