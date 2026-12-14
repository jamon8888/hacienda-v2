# HCV2-09 lexicon implementation evidence

## Included

- Matter-scoped lexicon snapshots are stored under `.haven/lexicon/`, encrypted
  with the gateway's vault cipher and loaded at gateway startup.
- Authenticated REST routes expose list, candidate creation, candidate edits,
  confirmation, and removal at `/v1/lexicon`.
- Mutations write metadata-only audit events (entry ID, review status, alias
  count). Canonical values and aliases are not copied into the audit log.
- Candidate and confirmed aliases are scanned on each detector call, so edits
  are visible immediately without restarting the gateway. Both states are
  tokenized; the manifest records which state produced the detection.
- Matching folds common Latin accents, punctuation and whitespace, accepts
  title-prefixed/suffixed forms, and recognizes reversed two-to-four-word
  aliases. Detection offsets map back to the original UTF-8 text.

## Verification

- `cargo check -p haven-gateway` — passed.
- No tests were run for this implementation slice.

## Scope boundary

The lexicon detector currently matches extracted text. File and directory path
pseudonymization is not wired into the scanner yet, so path aliases do not
claim coverage in this slice. Alias and canonical values are returned by the
authenticated steward API by design; logs contain only metadata.
