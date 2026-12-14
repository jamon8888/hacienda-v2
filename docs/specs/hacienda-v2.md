# Hacienda v2: PII-safe agentic matter workspaces

Status: implementation spec, derived from the December 13, 2026 PRD v0.2.
Product name in this spec and its delivery plan: **Hacienda**.

## Problem Statement

A lawyer cannot safely give an ordinary coding agent access to a matter folder:
file contents, paths, metadata, tool results, and follow-up requests can carry
identifiers or privileged facts to a model provider. A request proxy alone does
not protect local file reads, and the current prototype changes protocol fields
while missing common French and English entities. The firm also needs usable
answers, editable Word deliverables, and evidence of what was blocked or
restored. Pseudonymized text can still be personal data and a narrative can
identify a person; this product must not claim anonymity.

## Solution

Hacienda creates a clean, pseudonymized mirror of each matter. An agent works
only in that mirror. Originals, the entity lexicon, vault, provider credentials,
and keys stay outside the agent's read boundary. Ingest extracts files and
metadata, applies a matter lexicon and bilingual detection, and quarantines
uncertain material. A gateway checks outbound content, blocks known originals,
and preserves the provider wire protocol. Placeholders remain in agent tool
arguments. An authenticated human view restores text for display; a separate
approved apply action creates a new rehydrated deliverable.

The v1 path covers Claude Desktop Code and Codex desktop with CLI parity on
macOS and Windows. Streaming compatibility and desktop policy enforcement are
Phase 0 findings to verify, not assumptions that implementation may rely on.

## User Stories

1. As a lawyer, I want to open a matter through a clean mirror so an agent can
   work without reading originals.
2. As a lawyer, I want familiar folder structure and readable extracted text so
   searching and drafting remain useful.
3. As a lawyer, I want event dates preserved unless policy says otherwise so
   deadline calculations remain correct.
4. As a lawyer, I want blocked requests to explain the rule without exposing
   the hidden value.
5. As a lawyer, I want displayed answers restored after a presence check while
   agent tool arguments stay pseudonymized.
6. As a lawyer, I want to approve a Word deliverable and receive a new file
   that keeps styles, tables, numbering, and tracked changes.
7. As a lawyer, I want originals never overwritten by the agent or apply flow.
8. As a steward, I want to seed parties, counsel, companies, roles, and aliases
   from matter documents, then confirm or correct them once.
9. As a steward, I want a lexicon edit to update all content, paths, and gateway
   checks without losing the change on rescan or restart.
10. As a steward, I want low-confidence OCR or detection results quarantined
    until review so uncertain content cannot reach the agent.
11. As a steward, I want side-by-side original and mirror views with warnings
    and coverage information so I can clear or correct documents.
12. As firm IT, I want the agent restricted to the mirror and a local gateway
    credential so originals, vault material, and provider keys are unreachable.
13. As firm IT, I want installer-managed desktop configuration that can be
    verified and rolled back on uninstall.
14. As firm IT, I want local-only matters to have no cloud inference path.
15. As firm IT, I want a gateway crash, unknown request shape, or upstream error
    to stop egress rather than degrade protection.
16. As a DPO, I want an exportable keyed audit that records actions without
    values or file paths.
17. As a DPO, I want published per-type recall and canary results for French,
    English, and mixed legal documents.
18. As a client, I want the firm to use explicit policy tiers and describe
    residual risk accurately.
19. As an agent operator, I want full streaming tool-call sessions to complete
    through the gateway in both supported clients.
20. As an agent operator, I want placeholders to stay stable across turns and
    restarts, including literal text that resembles a token.

## Implementation Decisions

### Trust and data flow

- The matter has separate trusted and placeholder zones. Session startup
  refuses a mirror location that contains originals, the vault, or keys. An
  installer verifies the agent's effective file and network access, including
  paths outside model traffic. This is the safe path for R1, R2, and S1–S3.
- The mirror uses pseudonymized path components and text. Office, PDF, email,
  HTML, Markdown, plain text, and code extraction are supported; native text is
  preferred and scanned pages use local OCR. Images and identity scans appear
  only as withheld stubs. Extraction includes metadata, comments, tracked
  changes, headers, footers, and attachment names (R1, R4, R6, R7).
- A content-hash cache and watcher update changed files atomically. Every
  document has an extraction, detection, tokenization, and review state.
  Low-confidence pages or coverage gaps stay out of the mirror until cleared
  (R3, R5).

### Detection and tokens

- A persisted matter lexicon stores entity type, role, aliases, and candidate
  status. Matching covers case, accents, order, titles, initials, hyphenation,
  elisions, line breaks, tables, content, metadata, and paths. Candidates are
  matched and visibly flagged until confirmed (R8–R11).
- Both French and English packs run for every matter. Structured IDs use
  format and checksum validation; ambiguous dates require a birth cue; plain
  digit runs do not become phones. Neural detection runs at ingest only, with
  its model chosen from measured bilingual evaluation. Confirmed lexicon
  entities have the 100% occurrence goal in content and paths; auto-detected
  recall is reported by entity type, never described as perfect.
- Tokens use a persisted matter nonce, role or type, and entity index. Literal
  token-shaped source text is escaped. Alias forms round-trip to natural text;
  altered or unknown placeholders are refused and audited (R24).

### Gateway and human boundary

- Parse known Messages and Responses envelopes and scan only content-bearing
  fields. Preserve model IDs, tool and response IDs, signatures, encrypted
  reasoning, cache controls, and opaque blocks. Reject unrecognized blocks or
  parse errors. Support Messages token counting and streaming SSE, Responses
  streaming, tool-call continuation, and protocol headers (R12–R18).
- Normalize and inspect every outbound content path against known originals
  and lexicon aliases. A hit blocks before forwarding; errors identify a rule,
  not the value. Unknown upstream or protocol conditions fail closed. Cache
  scans by content hash without weakening the tripwire (R17, R18, R20).
- A display response may restore text only after surface-bound credentials and
  user presence. Tool arguments remain tokens. Raw document view is unlocked
  per document and logged. Apply creates a new Word file, preserving document
  structure and refusing damaged tokens (R19, R21–R24).

### Operations and scope

- The vault uses an OS keychain-wrapped data key and passphrase recovery with
  argon2id and a random salt. The agent inherits neither the passphrase nor the
  upstream provider credential. Audit records are keyed-hash chained and
  checkpointed, with counts and IDs only (S1–S4).
- Loopback surfaces have separate credentials and Host/Origin checks. Logs are
  scrubbed, telemetry is off by default, model bundles are pinned by hash,
  and installers and updates are signed (S5–S7).
- Matter tiers are Standard, Restricted, and Local-only. Restricted requires
  review before first egress. Local-only can reach only a self-hosted model.
  Tier details, provider terms, and customer claims require design-partner and
  counsel validation before release.
- Legacy semantic search, sidecar search, and fact Q&A are removed from the v1
  path after mirror-based agent search is demonstrated. A license decision is
  required before external distribution.

## Testing Decisions

- Test external behavior at the highest useful seam: a captured provider
  request and full agent session for gateway guarantees; a generated mirror
  tree for ingest guarantees; a Word document round trip for apply. Keep unit
  and property tests for token encoding, matching, state persistence, and
  fail-closed branches.
- Replay real Claude and Codex sessions against a provider stub, including
  streaming deltas, tool calls, errors, follow-up turns, and split tokens. The
  release gate is **zero seeded canary bytes in recorded outbound traffic**
  across both clients and both languages, with useful legal tasks completing.
- Build labeled French, English, and mixed legal eval sets. Publish precision
  and recall by type; set numeric gates only after Phase 0/3 measurements.
  Every new adversarial miss becomes a regression case.
- Use extraction goldens for each document type, metadata, OCR noise, and
  hostile input. Require bounded time and memory for malformed files. Use
  security tests for vault access, spoofed restore, local web attacks, logging,
  and local-only egress. Benchmark on a reference workstation.
- Existing gateway integration tests, pipeline round-trip tests, and vault
  manifest and audit tests are starting points. Passing the current unit suite
  is necessary but does not establish a safe agent session.

## Out of Scope

- Chat and Cowork surfaces without a file-working agent; unrelated agent
  frameworks; a multi-tenant cloud service.
- In-place editing of originals, pixel-level image redaction, training a new
  detection model, date shifting, and a semantic search or fact Q&A product.
- Claims that pseudonymization is anonymization or that undeclared entities
  have zero leakage risk.

## Further Notes

- Phase 0 must settle deployment mode, Word round-trip method, tier and date
  policies, neural model choice, dependency reuse, and distribution license.
  Default recommendations from the PRD are hypotheses until tested.
- Current Codex gateway guidance requires a complete Responses API flow,
  including incremental SSE, tool-call round trips, and separate control of
  other network paths. A text-only proxy test is not a compatibility gate.
- The [delivery plan](../plans/hacienda-v2-roadmap.md) tracks each requirement
  and the issue that implements or verifies it. Focused contracts cover the
  [wire](hacienda-v2-wire.md), [mirror](hacienda-v2-mirror.md),
  [human boundary](hacienda-v2-human-boundary.md), and
  [release](hacienda-v2-release.md).
