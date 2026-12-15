"""Focused tests for the HCV2-03 Word round-trip spike.

Run from this directory:
    python3 -m unittest -v test_roundtrip
"""

from __future__ import annotations

import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import roundtrip_spike as spike  # noqa: E402


class RoundTripTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="word-roundtrip-test-")
        self.dir = Path(self.tmp.name)
        self.source = self.dir / "firm_matter.original.docx"
        self.template = self.dir / "firm_template.docx"
        spike.build_firm_fixture(self.source)
        spike.build_template(self.template)
        self.source_hash = spike.sha256(self.source)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def _assert_original_untouched(self) -> None:
        self.assertEqual(spike.sha256(self.source), self.source_hash)

    def test_fixture_covers_styles_tables_numbering_and_tracked_changes(self) -> None:
        counts = spike.analyze(self.source)["counts"]
        for feature in ("pStyle", "rStyle", "tblStyle", "tbl", "tr", "tc"):
            self.assertGreater(counts[feature], 0, f"missing {feature}")
        for feature in ("numPr", "ins", "del", "delText", "track_revisions"):
            self.assertGreater(counts[feature], 0, f"missing {feature}")
        text = "\n".join(spike.extract_paragraphs(self.source))
        self.assertIn("[[PII_ADDR_000006]]", text)  # token split across runs

    def test_patch_writes_new_file_and_never_changes_original(self) -> None:
        output = self.dir / "applied.patch.docx"
        result = spike.patch_package(self.source, output, spike.RESTORATION)
        self.assertEqual(result, output)
        self.assertTrue(output.is_file())
        self.assertNotEqual(output.resolve(), self.source.resolve())
        with self.assertRaises(ValueError):
            spike.patch_package(self.source, self.source, spike.RESTORATION)
        self._assert_original_untouched()

    def test_patch_preserves_structure_and_every_other_package_part(self) -> None:
        output = self.dir / "applied.patch.docx"
        spike.patch_package(self.source, output, spike.RESTORATION)
        report = spike.compare(self.source, output, spike.RESTORATION)

        self.assertTrue(report["parts"]["byte_for_byte_preserved"])
        self.assertEqual(report["parts"]["changed"], ["word/document.xml"])
        self.assertEqual(report["parts"]["changed_text_parts"], ["word/document.xml"])
        self.assertEqual(report["parts"]["changed_other_parts"], [])
        self.assertEqual(len(report["parts"]["unchanged"]), report["parts"]["total"] - 1)
        for name, metric in report["structure"].items():
            self.assertTrue(metric["preserved"], f"{name} changed: {metric}")
        self.assertEqual(report["restoration"]["placeholders_remaining"], 0)
        self.assertTrue(report["restoration"]["all_approved_values_present"])
        self.assertTrue(report["output_readable_ooxml"])
        self._assert_original_untouched()

    def test_patch_handles_split_run_and_xml_escaping(self) -> None:
        output = self.dir / "applied.patch.docx"
        spike.patch_package(self.source, output, spike.RESTORATION)
        with zipfile.ZipFile(output) as archive:
            document = archive.read("word/document.xml").decode("utf-8")
        self.assertIn("12 rue Saint-Denis, Montréal", document)
        self.assertIn("Beaumont &amp; Fils S.E.N.C.", document)
        self.assertNotIn("[[PII_", document)
        self.assertNotIn("000006]]", document)
        # Both runs survived: the split token did not force a run merge.
        self.assertEqual(document.count("<w:t>"), spike.analyze(self.source)["counts"]["t"])

    def test_regeneration_loses_source_structure(self) -> None:
        output = self.dir / "applied.regenerated.docx"
        spike.regenerate(self.source, self.template, output, spike.RESTORATION)
        report = spike.compare(self.source, output, spike.RESTORATION)

        self.assertFalse(report["parts"]["byte_for_byte_preserved"])
        for feature in ("ins", "del", "delText", "numPr", "rStyle", "tbl", "tr", "tc", "tblStyle", "track_revisions"):
            self.assertFalse(report["structure"][feature]["preserved"], f"{feature} unexpectedly preserved")
        self.assertTrue(report["restoration"]["all_approved_values_present"])
        self.assertTrue(report["output_readable_ooxml"])
        self._assert_original_untouched()

    def test_both_approaches_refuse_unknown_or_modified_tokens(self) -> None:
        modified = self.dir / "modified.original.docx"
        parts = spike.read_docx(self.source)
        parts["word/document.xml"] = parts["word/document.xml"].replace(
            b"[[PII_NAME_000001]]", b"[[PII_NAME_000999]]"
        )
        spike.write_docx(modified, parts)

        for method in (
            lambda target: spike.patch_package(modified, target, spike.RESTORATION),
            lambda target: spike.regenerate(modified, self.template, target, spike.RESTORATION),
        ):
            target = self.dir / f"should-not-exist-{len(list(self.dir.glob('should-not-exist-*')))}.docx"
            with self.assertRaises(spike.UnknownTokenError):
                method(target)
            self.assertFalse(target.exists())

    def test_missing_expected_token_fails_closed(self) -> None:
        partial = self.dir / "partial.original.docx"
        parts = spike.read_docx(self.source)
        parts["word/document.xml"] = parts["word/document.xml"].replace(
            b"[[PII_ADDR_", b"[[PII_ADDR_SPLIT_"
        )
        spike.write_docx(partial, parts)
        target = self.dir / "should-not-exist-partial.docx"
        with self.assertRaises(spike.TokenError):
            spike.patch_package(partial, target, spike.RESTORATION)
        self.assertFalse(target.exists())


if __name__ == "__main__":
    unittest.main()
