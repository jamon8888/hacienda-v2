#!/usr/bin/env python3
"""Hacienda Phase 0 (HCV2-03) Word round-trip spike.

Compares two ways of producing a *new* Word deliverable from a tokenised
matter document:

  * patch_package   -- edit only the text nodes of the existing OOXML parts;
  * regeneration    -- extract plain text and rebuild a document from a firm
                       template.

Only synthetic fixtures are used. No external Python packages are required
(standard library only), and no original file is ever opened for writing.

Run:
    python3 roundtrip_spike.py --out /tmp/word-roundtrip-run --json /tmp/report.json

Tests:
    python3 -m unittest -v test_roundtrip
"""

from __future__ import annotations

import argparse
import hashlib
import html
import io
import json
import re
import tempfile
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

W = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
TOKEN_RE = re.compile(r"\[\[PII_[A-Z]+_[0-9]{6}\]\]")
# The lookahead stops <w:tbl>/<w:tblPr> from being mistaken for text nodes.
TEXT_TAG_START_RE = re.compile(r"<w:(?:t|delText)(?=[\s>/])")
TEXT_NODE_RE = re.compile(r"<w:(t|delText)(?=[\s>/])([^>]*)>(.*?)</w:\1>", re.DOTALL)

# Synthetic restoration map. Values deliberately include an ampersand and
# accented characters to exercise XML escaping. These stand in for the vault's
# approved, surface-bound restoration set; no real personal data is present.
RESTORATION = {
    "[[PII_NAME_000001]]": "Ms. Claire Beaumont",
    "[[PII_EMAIL_000002]]": "claire.beaumont@example-law.ca",
    "[[PII_ORG_000003]]": "Beaumont & Fils S.E.N.C.",
    "[[PII_PERSON_000004]]": "Claire",
    "[[PII_DATE_000005]]": "12 January 2026",
    "[[PII_ADDR_000006]]": "12 rue Saint-Denis, Montréal",
}


class TokenError(ValueError):
    """Fail-closed error for an unknown, missing or modified placeholder."""


class UnknownTokenError(TokenError):
    pass


class MissingTokenError(TokenError):
    pass


# ---------------------------------------------------------------------------
# Synthetic OOXML fixtures
# ---------------------------------------------------------------------------

DOCUMENT_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="FirmTitle"/></w:pPr><w:r><w:rPr><w:rStyle w:val="Emphasis"/></w:rPr><w:t>Matter brief for [[PII_NAME_000001]]</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Prepared by [[PII_EMAIL_000002]]</w:t></w:r></w:p>
    <w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/></w:tblPr>
      <w:tr><w:tc><w:p><w:r><w:t>Client</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>[[PII_ORG_000003]]</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>Stage</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Active</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:p><w:r><w:t>Reviewed </w:t></w:r><w:ins w:id="1" w:author="counsel" w:date="2026-12-01T00:00:00Z"><w:r><w:t>by [[PII_PERSON_000004]]</w:t></w:r></w:ins><w:del w:id="2" w:author="counsel" w:date="2026-12-01T00:00:00Z"><w:r><w:delText>draft [[PII_DATE_000005]]</w:delText></w:r></w:del></w:p>
    <w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:rPr><w:rStyle w:val="Emphasis"/></w:rPr><w:t>Address: [[PII_ADDR_</w:t></w:r><w:r><w:t>000006]]</w:t></w:r></w:p>
  </w:body>
</w:document>
"""

STYLES_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="FirmTitle"><w:name w:val="Firm Title"/></w:style>
  <w:style w:type="paragraph" w:styleId="BodyText"><w:name w:val="Body Text"/></w:style>
  <w:style w:type="character" w:styleId="Emphasis"><w:name w:val="Emphasis"/></w:style>
  <w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/></w:style>
</w:styles>
"""

TEMPLATE_STYLES_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="BodyText"><w:name w:val="Body Text"/></w:style>
  <w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/></w:style>
</w:styles>
"""

NUMBERING_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl></w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>
"""

TEMPLATE_NUMBERING_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="lowerLetter"/><w:lvlText w:val="%1)"/></w:lvl></w:abstractNum>
  <w:num w:numId="7"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>
"""

SETTINGS_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:trackRevisions/></w:settings>
"""

TEMPLATE_SETTINGS_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:defaultTabStop w:val="720"/></w:settings>
"""

TEMPLATE_DOCUMENT_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:t>__BODY__</w:t></w:r></w:p>
  </w:body>
</w:document>
"""

CONTENT_TYPES_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/>
  <Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>
</Types>
"""

ROOT_RELS_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>
"""

DOCUMENT_RELS_XML = """<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>
"""


def read_docx(path: Path) -> dict[str, bytes]:
    with zipfile.ZipFile(path) as archive:
        return {name: archive.read(name) for name in archive.namelist()}


def write_docx(path: Path, parts: dict[str, bytes]) -> None:
    """Create a new package. Never call this with an original path."""
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, content in parts.items():
            archive.writestr(name, content)


def _base_parts(document: str, styles: str, numbering: str, settings: str) -> dict[str, bytes]:
    return {
        "[Content_Types].xml": CONTENT_TYPES_XML.encode("utf-8"),
        "_rels/.rels": ROOT_RELS_XML.encode("utf-8"),
        "word/document.xml": document.encode("utf-8"),
        "word/_rels/document.xml.rels": DOCUMENT_RELS_XML.encode("utf-8"),
        "word/styles.xml": styles.encode("utf-8"),
        "word/numbering.xml": numbering.encode("utf-8"),
        "word/settings.xml": settings.encode("utf-8"),
    }


def build_firm_fixture(path: Path) -> Path:
    """Write a synthetic matter document covering all four required features."""
    write_docx(path, _base_parts(DOCUMENT_XML, STYLES_XML, NUMBERING_XML, SETTINGS_XML))
    return path


def build_template(path: Path) -> Path:
    """Write a synthetic firm template used by the regeneration approach."""
    write_docx(
        path,
        _base_parts(
            TEMPLATE_DOCUMENT_XML,
            TEMPLATE_STYLES_XML,
            TEMPLATE_NUMBERING_XML,
            TEMPLATE_SETTINGS_XML,
        ),
    )
    return path


# ---------------------------------------------------------------------------
# Approach A: minimal package/XML patch
# ---------------------------------------------------------------------------


def _xml_escape(text: str) -> str:
    return text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def _validate_tokens(found: set[str], restoration: dict[str, str]) -> None:
    unknown = sorted(found - set(restoration))
    if unknown:
        raise UnknownTokenError(f"unknown or modified placeholder(s): {', '.join(unknown)}")
    missing = sorted(set(restoration) - found)
    if missing:
        raise MissingTokenError(f"expected placeholder(s) not present: {', '.join(missing)}")


def patch_text_part(xml: str, restoration: dict[str, str]) -> str:
    """Replace approved tokens in w:t / w:delText nodes, leaving all markup intact.

    Text nodes are located in document order and their unescaped contents are
    concatenated. A token that spans runs is restored into the first node and
    removed from the later nodes, so run properties and tracked-change wrappers
    are preserved.
    """
    nodes = []
    for match in TEXT_NODE_RE.finditer(xml):
        tag, attrs, inner = match.group(1), match.group(2), match.group(3)
        nodes.append(
            {
                "start": match.start(),
                "end": match.end(),
                "prefix": f"<w:{tag}{attrs}>",
                "suffix": f"</w:{tag}>",
                "inner": inner,
                "text": html.unescape(inner),
            }
        )

    char_map: list[tuple[int, int]] = []
    concat_parts: list[str] = []
    for node_index, node in enumerate(nodes):
        for local_index, char in enumerate(node["text"]):
            char_map.append((node_index, local_index))
            concat_parts.append(char)
    concat = "".join(concat_parts)

    found = {match.group(0) for match in TOKEN_RE.finditer(concat)}
    _validate_tokens(found, restoration)

    edits: dict[int, list[tuple[int, int, str]]] = {}
    for match in TOKEN_RE.finditer(concat):
        token = match.group(0)
        first_node, first_offset = char_map[match.start()]
        last_node, last_offset = char_map[match.end() - 1]
        value = restoration[token]
        if first_node == last_node:
            edits.setdefault(first_node, []).append((first_offset, last_offset + 1, value))
        else:
            edits.setdefault(first_node, []).append(
                (first_offset, len(nodes[first_node]["text"]), value)
            )
            for node_index in range(first_node + 1, last_node + 1):
                end = last_offset + 1 if node_index == last_node else len(nodes[node_index]["text"])
                edits.setdefault(node_index, []).append((0, end, ""))

    for node_index, node_edits in edits.items():
        text = nodes[node_index]["text"]
        for start, end, replacement in sorted(node_edits, key=lambda edit: edit[0], reverse=True):
            text = text[:start] + replacement + text[end:]
        nodes[node_index]["new_inner"] = _xml_escape(text)

    for node in sorted(nodes, key=lambda item: item["start"], reverse=True):
        new_inner = node.get("new_inner", node["inner"])
        replacement = node["prefix"] + new_inner + node["suffix"]
        xml = xml[: node["start"]] + replacement + xml[node["end"] :]
    return xml


def patch_package(source: Path, output: Path, restoration: dict[str, str]) -> Path:
    """Create output by patching text-bearing XML parts; source is read-only."""
    if source.resolve() == output.resolve():
        raise ValueError("apply must never write to the original path")
    parts = read_docx(source)
    for name, content in parts.items():
        if not (name.startswith("word/") and name.endswith(".xml")):
            continue
        if not TEXT_TAG_START_RE.search(content.decode("utf-8")):
            continue
        patched = patch_text_part(content.decode("utf-8"), restoration)
        parts[name] = patched.encode("utf-8")
    write_docx(output, parts)
    return output


# ---------------------------------------------------------------------------
# Approach B: regeneration from a firm template
# ---------------------------------------------------------------------------


def extract_paragraphs(source: Path) -> list[str]:
    """Extract plain text per paragraph, including tracked insertion/deletion text."""
    xml = read_docx(source)["word/document.xml"].decode("utf-8")
    root = ET.fromstring(xml)
    paragraphs = []
    for paragraph in root.iter(f"{{{W}}}p"):
        pieces = []
        for node in paragraph.iter():
            if node.tag in (f"{{{W}}}t", f"{{{W}}}delText") and node.text:
                pieces.append(node.text)
        paragraphs.append("".join(pieces))
    return paragraphs


def regenerate(source: Path, template: Path, output: Path, restoration: dict[str, str]) -> Path:
    """Create output by extracting plain text and filling a firm template."""
    if source.resolve() == output.resolve() or template.resolve() == output.resolve():
        raise ValueError("apply must never write to an original or template path")
    plain = "\n".join(extract_paragraphs(source))
    found = {match.group(0) for match in TOKEN_RE.finditer(plain)}
    _validate_tokens(found, restoration)
    for token, value in restoration.items():
        plain = plain.replace(token, value)

    parts = read_docx(template)
    marker = '<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:t>__BODY__</w:t></w:r></w:p>'
    template_document = parts["word/document.xml"].decode("utf-8")
    if marker not in template_document:
        raise ValueError("template is missing the __BODY__ marker paragraph")
    body = "".join(
        f'<w:p><w:pPr><w:pStyle w:val="BodyText"/></w:pPr><w:r><w:t>{_xml_escape(line)}</w:t></w:r></w:p>'
        for line in plain.split("\n")
        if line
    )
    parts["word/document.xml"] = template_document.replace(marker, body).encode("utf-8")
    write_docx(output, parts)
    return output


# ---------------------------------------------------------------------------
# Fidelity measurement
# ---------------------------------------------------------------------------

STRUCTURE_TAGS = (
    "p",
    "tbl",
    "tr",
    "tc",
    "numPr",
    "pStyle",
    "rStyle",
    "tblStyle",
    "ins",
    "del",
    "t",
    "delText",
)


def analyze(path: Path) -> dict:
    parts = read_docx(path)
    document = parts["word/document.xml"].decode("utf-8")
    root = ET.fromstring(document)
    counts = {tag: len(root.findall(f".//{{{W}}}{tag}")) for tag in STRUCTURE_TAGS}
    styles_root = ET.fromstring(parts["word/styles.xml"].decode("utf-8"))
    numbering_root = ET.fromstring(parts["word/numbering.xml"].decode("utf-8"))
    settings = parts["word/settings.xml"].decode("utf-8")
    text = "\n".join(extract_paragraphs(path))
    return {
        "parts": sorted(parts),
        "part_bytes": parts,
        "counts": {
            **counts,
            "style_definitions": len(styles_root.findall(f"{{{W}}}style")),
            "abstract_num": len(numbering_root.findall(f"{{{W}}}abstractNum")),
            "num_instances": len(numbering_root.findall(f"{{{W}}}num")),
            "track_revisions": int("<w:trackRevisions/>" in settings),
        },
        "text": text,
    }


def compare(source: Path, output: Path, restoration: dict[str, str]) -> dict:
    before = analyze(source)
    after = analyze(output)
    changed = sorted(
        name
        for name in set(before["part_bytes"]) | set(after["part_bytes"])
        if before["part_bytes"].get(name) != after["part_bytes"].get(name)
    )
    unchanged = sorted(set(before["part_bytes"]) - set(changed))
    text_bearing = {
        name
        for name, content in before["part_bytes"].items()
        if name.startswith("word/")
        and name.endswith(".xml")
        and TEXT_TAG_START_RE.search(content.decode("utf-8"))
    }
    changed_text_parts = sorted(set(changed) & text_bearing)
    changed_other_parts = sorted(set(changed) - text_bearing)
    output_text = after["text"]
    return {
        "structure": {
            name: {
                "source": before["counts"][name],
                "output": after["counts"][name],
                "preserved": before["counts"][name] == after["counts"][name],
            }
            for name in before["counts"]
        },
        "parts": {
            "total": len(before["part_bytes"]),
            "unchanged": unchanged,
            "changed": changed,
            "changed_text_parts": changed_text_parts,
            "changed_other_parts": changed_other_parts,
            "byte_for_byte_preserved": not changed_other_parts,
        },
        "restoration": {
            "placeholders_remaining": len(TOKEN_RE.findall(output_text)),
            "approved_values_present": {
                token: value in output_text for token, value in restoration.items()
            },
            "all_approved_values_present": all(value in output_text for value in restoration.values()),
        },
        "output_readable_ooxml": all(
            ET.fromstring(content) is not None
            for name, content in after["part_bytes"].items()
            if name.endswith(".xml") or name.endswith(".rels")
        ),
    }


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(out_dir: Path) -> dict:
    out_dir.mkdir(parents=True, exist_ok=True)
    source = out_dir / "firm_matter.original.docx"
    template = out_dir / "firm_template.docx"
    patched = out_dir / "firm_matter.applied.patch.docx"
    regenerated = out_dir / "firm_matter.applied.regenerated.docx"

    build_firm_fixture(source)
    build_template(template)
    before_hash = sha256(source)

    patch_package(source, patched, RESTORATION)
    regenerate(source, template, regenerated, RESTORATION)
    after_hash = sha256(source)

    return {
        "fixture": source.name,
        "outputs": [patched.name, regenerated.name],
        "original_sha256_before": before_hash,
        "original_sha256_after": after_hash,
        "original_unchanged": before_hash == after_hash,
        "fixture_features": analyze(source)["counts"],
        "patch_package": compare(source, patched, RESTORATION),
        "regeneration": compare(source, regenerated, RESTORATION),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", help="directory for generated fixtures and outputs (default: temp)")
    parser.add_argument("--json", help="also write the measurement report to this path")
    args = parser.parse_args(argv)
    out_dir = Path(args.out) if args.out else Path(tempfile.mkdtemp(prefix="word-roundtrip-"))
    report = run(out_dir)
    rendered = json.dumps(report, indent=2, sort_keys=True, ensure_ascii=False)
    if args.json:
        Path(args.json).write_text(rendered + "\n", encoding="utf-8")
    print(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
