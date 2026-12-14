# Hacienda v2 human boundary and trusted storage contract

Parent: `hacienda-v2.md`. Covers R19, R21–R24 and S1–S6.

## Observable behavior

1. The review UI shows original and mirror side by side, with entity coverage,
   OCR warnings, and quarantine status. Raw viewing requires a fresh unlock
   for that document, and every unlock is audited.
2. A client-supplied header cannot claim a trusted UI surface. Display
   restoration requires a surface-bound credential and user presence. Only
   displayed text is restored; tool-call arguments and agent files retain
   placeholders.
3. Apply requires explicit user approval and presence. It creates a new Word
   deliverable beside the originals, preserving styles, tables, numbering,
   and tracked changes. It never overwrites an original and refuses unknown
   or modified tokens.
4. The vault and manifests live outside the mirror and agent read boundary.
   The data key is wrapped by the OS keychain and a passphrase-derived recovery
   key with a random salt. Neither the passphrase nor provider key enters the
   agent environment.
5. Tokenize, block, restore, unlock, lexicon change, and apply actions produce
   append-only keyed audit records. Records contain counts and IDs, not values
   or file paths; checkpoints support tamper-evident export.
6. Loopback proxy, review and restore surfaces use distinct credentials and
   enforce Host and Origin checks. Logs are scrubbed and telemetry is off by
   default.

## Interface and test seams

- Test a real UI-to-gateway unlock and apply flow, including a spoofed agent
  request and expired presence proof. Compare the output Word package with
  fixtures for structure and text.
- Test vault read attempts from the agent account, credential inheritance,
  key loss/recovery, audit truncation or modification, and a browser-origin
  request to loopback services.
- A safe display test must assert that the provider and all subsequent tool
  calls still carry placeholders after the human sees restored text.

## Exclusions

Authorized human misuse cannot be made impossible by this boundary; the
product makes restoration attributable and visible. The agent never writes
rehydrated values back into its mirror.
