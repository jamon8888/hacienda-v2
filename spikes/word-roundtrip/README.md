# Word round-trip spike (HCV2-03, Phase 0)

A narrow, dependency-free spike that compares two ways to produce a **new**
Word deliverable from a tokenised matter document:

- `patch_package` — edit only `<w:t>` / `<w:delText>` text in a copied OOXML
  package, leaving all other markup and parts untouched;
- `regenerate` — extract plain text and fill a synthetic firm template.

Fixtures are synthetic OOXML built with `zipfile`; no real matter documents and
no external Python packages are used. Both paths write a new output file and
never modify the original or template. Both refuse unknown, modified or missing
placeholders and escape restored values.

## Files

- `roundtrip_spike.py` — fixture builder, both approaches, fidelity measurement,
  and a CLI that writes a JSON report.
- `test_roundtrip.py` — seven focused `unittest` tests covering fixture features,
  original-file immutability, structure/part preservation, split-run handling,
  escaping, regeneration losses, and fail-closed token refusals.
- `evidence.md` — measured fidelity table, limitations, and the v1
  recommendation (package/XML patch).

## Run

    cd spikes/word-roundtrip
    python3 -m unittest -v test_roundtrip
    python3 roundtrip_spike.py --out /tmp/word-roundtrip-run --json /tmp/report.json

The CLI prints the same JSON report it writes with `--json`. Generated packages
go only into the directory passed to `--out` (or a fresh temp directory).

This spike does not build the apply UI, gateway route, or vault integration;
those are tracked separately as HCV2-17/HCV2-18.
