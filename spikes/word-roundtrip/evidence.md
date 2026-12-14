# HCV2-03 Word round-trip spike: evidence and decision

Scope: Phase 0 spike only. Synthetic OOXML fixtures, no real matter documents,
no apply UI, no gateway or vault integration. The two candidate methods are
compared on their ability to produce a **new, readable** Word deliverable while
preserving styles, tables, numbering and tracked changes.

## Method

`roundtrip_spike.py` builds two synthetic packages from the Python standard
library, then runs both approaches against the same fixture:

1. **Package/XML patch** (`patch_package`): read each `word/*.xml` part, edit only
   the text inside `<w:t>` and `<w:delText>` nodes, and write a **new** package.
   All markup, attributes, and every other part are copied unchanged. A token
   split across runs is restored into the first run and removed from the later
   runs, keeping both runs and their properties.
2. **Regeneration from a firm template** (`regenerate`): extract plain paragraph
   text from the fixture, restore approved tokens, and fill a `__BODY__` marker
   in a template package.

Both methods fail closed: every token-shaped string must be in the approved
restoration map and every approved token must be present; otherwise no output is
written. Escaping (`&` → `&amp;`) is applied to restored values.

## Fixture coverage

Synthetic fixture `firm_matter.original.docx` (7 parts) contains 8 paragraphs,
4 style definitions, 2 paragraph-style references, 2 character-style
references, a 2×2 table with a table-style reference, one numbered paragraph,
one tracked insertion, one tracked deletion (`<w:delText>`), the
`<w:trackRevisions/>` setting, and 6 placeholders. One placeholder
(`[[PII_ADDR_000006]]`) is deliberately split across two adjacent runs. All
placeholders are synthetic; no real personal data is used.

## Measured fidelity

Counts are taken from the OOXML structure of the source and of each output.
"Byte-identical parts" compares the compressed package members directly.

| Property | Source | Package/XML patch | Template regeneration |
| --- | ---: | ---: | ---: |
| Package parts | 7 | 7 | 7 |
| Parts byte-identical to source | — | 6/7 (all except `document.xml`) | 3/7 |
| Non-text parts byte-identical to source | — | 4/4 | 1/4 |
| Paragraphs (`w:p`) | 8 | 8 (preserved) | 8 (preserved) |
| Style definitions | 4 | 4 (preserved) | 2 (lost 2) |
| Paragraph-style refs (`w:pStyle`) | 2 | 2 (preserved) | 8 (flattened to `BodyText`) |
| Character-style refs (`w:rStyle`) | 2 | 2 (preserved) | 0 (lost) |
| Tables / rows / cells | 1 / 2 / 4 | 1 / 2 / 4 (preserved) | 0 / 0 / 0 (lost) |
| Table-style refs (`w:tblStyle`) | 1 | 1 (preserved) | 0 (lost) |
| Numbering properties (`w:numPr`) | 1 | 1 (preserved) | 0 (lost) |
| Abstract numbering / instances | 1 / 1 | 1 / 1 (preserved) | 1 / 1 (present but unused) |
| Tracked insertions (`w:ins`) | 1 | 1 (preserved) | 0 (lost) |
| Tracked deletions (`w:delText`) | 1 | 1 (preserved) | 0 (lost) |
| `trackRevisions` setting | 1 | 1 (preserved) | 0 (lost) |
| Placeholders remaining | 6 | 0 | 0 |
| Approved values restored | — | 6/6 | 6/6 |
| Split-run token restored | — | yes, both runs kept | flattened to plain text |
| All XML well-formed; zip integrity OK | — | yes | yes |

Original SHA-256 before and after both approaches:
`05316281e662e492c6a037a94f8a8b8036a7a12ddbb85a9c93dd2919ade834b9`.
No original, template, or fixture file is opened for writing; both APIs reject
an output path equal to the source or template path.

## Limitations

- Fidelity is measured structurally (OOXML element counts, part bytes, XML
  well-formedness, zip integrity), not by opening the file in Word or by pixel
  comparison. Visual rendering, field updates and layout were not verified.
- Fixtures are synthetic and deliberately small. Real firm documents have
  headers, footers, footnotes, comments, content controls, images and complex
  numbering; the patch scans any `word/*.xml` part containing text nodes, but
  only `document.xml` is exercised here. A token spanning paragraph boundaries
  is not supported and should be treated as a damaged token.
- Restoring text that sits inside a tracked deletion keeps it marked as deleted;
  the spike does not accept or reject revisions. The v1 policy must decide this
  explicitly.
- A token split across runs is restored into the first run. If the split runs
  carry different formatting, the restored text takes the first run's
  properties. This is a narrow, measurable formatting loss.
- Refusals are raised, not audited. Audit records, surface-bound credentials,
  user presence and the review/apply UI belong to later phases (HCV2-17/18) and
  are out of scope here.

## Recommendation for v1

Adopt the **package/XML patch** as the v1 apply method. It restored 6/6 tokens
with zero placeholders left, kept every structural count identical to the
source, and left all six non-text parts byte-for-byte unchanged. Regeneration
restored text but destroyed the table (1→0), all tracked-change markers (2→0),
numbering application (1→0 `numPr`), character styles (2→0) and two style
definitions; it is only defensible for documents that are known to be generated
from the exact template and have no tracked changes.

Implementation notes for v1: keep the patch strictly to text nodes in a copied
package, fail closed on unknown/missing/altered tokens, restore with XML
escaping, write only a new deliverable path, and add the audited refusal path at
the gateway boundary. Recheck the tracked-deletion policy and cross-part tokens
against real firm fixtures in Phase 3.

## Reproduction

    cd spikes/word-roundtrip
    python3 -m unittest -v test_roundtrip
    python3 roundtrip_spike.py --out /tmp/word-roundtrip-run --json /tmp/report.json

Both commands use only the Python standard library.
