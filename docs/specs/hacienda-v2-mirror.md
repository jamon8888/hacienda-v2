# Hacienda v2 mirror and detection contract

Parent: `hacienda-v2.md`. Covers R1–R11, R24, SC3 and SC4.

## Observable behavior

1. Opening a matter produces a separate mirror of pseudonymized paths and
   extracted content. The agent process cannot read originals, the vault, or
   the lexicon store. Startup refuses unsafe path overlap.
2. Text and code retain their form with tokens substituted; office, PDF,
   spreadsheet, presentation, email, and HTML files yield useful clean text.
   Images and identity scans appear only as withheld stubs.
3. Extraction scans properties, comments, tracked changes, headers, footers,
   PDF and email metadata, and attachment names. Native PDF text is preferred;
   scanned pages use local OCR with confidence. Low-confidence pages or
   low-coverage documents remain quarantined and absent from the mirror.
4. A steward can seed, confirm, edit, and remove matter entities and aliases.
   Matching covers content, paths, metadata, titles, case and accents, name
   order, initials, hyphenation, elisions, and line/table breaks. A confirmed
   entity has no remaining occurrence in the generated mirror.
5. A changed file is reprocessed atomically; an unchanged file is not. A
   lexicon change refreshes affected mirror content and the gateway's
   tripwire immediately. State survives restart.
6. Tokens are matter-scoped, persistent, collision-safe, and reversible only
   at the human boundary. Literal token-shaped text is escaped. A malformed
   token is refused, never guessed.

## Detection policy

- Run French and English packs together. Validate structured identifiers with
  checksums or constrained formats. Date-of-birth cues disambiguate dates;
  ordinary event dates remain usable unless a matter policy says otherwise.
- Do not classify timestamps, amounts, ports, or unstructured digit runs as
  phones. Preserve the correct entity type for cards and identity numbers.
- Evaluate neural candidates on labeled French, English, and mixed legal text.
  Neural inference runs at ingest only; a contextual second pass is optional.
  Publish precision and recall by type rather than a blanket safety claim.

## Interface and test seams

- Test the generated mirror tree, its path mapping, quarantine state, and
  watcher updates as the highest seam. Include fixture goldens for every
  format and metadata channel, including OCR noise and hostile files.
- Property-test token round trips, restart persistence, literal collisions,
  and altered-token refusal. Test confirmed lexicon entities across every
  occurrence and alias form in content and paths.
- Keep one synthetic bilingual canary corpus usable by mirror, gateway, and
  full-session gates. Every observed miss becomes a regression case.

## Exclusions

No pixel-level image redaction, in-place editing of originals, or training a
new neural model in v1.
