//! The real xberg adapter (PRD chapter 5.1): github.com/xberg-io/xberg,
//! crate `xberg` 1.5.x, in-process.
//!
//! The PRD's "xberg 1.5.x / 112 formats / MIT / native-first PDF" describes
//! this engine exactly (107 formats in 1.5.5); it is the successor of
//! kreuzberg and keeps the same guarantees:
//! - native-first PDF text layer (`pdf` = `pdf-native`, pure Rust), no
//!   C/pdfium dependency in this build;
//! - OCR backends (tesseract/paddle) are compiled OUT here:
//!   `[extraction] engine = "xberg"` extracts digital text only; per-page
//!   OCR for scanned PDFs arrives with the OCR provisioning (M3), and
//!   `disable_ocr` is set explicitly so image-only PDFs never stall;
//! - content is rendered as Markdown (`output_format`), matching the PRD
//!   "clean Markdown and plain text" contract;
//! - format detection is the engine's own (MIME sniffing): unsupported
//!   formats error, never guess.
//!
//! The crate is pinned exactly (`=1.5.5`); upgrades are deliberate bumps
//! reviewed against this adapter's tests, never silent semver drift.

use std::path::Path;
use std::sync::OnceLock;

use tokio::runtime::{Builder, Runtime};
use tracing::debug;
use xberg::{ExtractInput, ExtractionConfig, OutputFormat};

use haven_common::error::{HavenError, Result};

use crate::store::{Extractor, RawDoc};

/// Extensions the engine accepts with the feature set this workspace
/// compiles (pdf/office/excel/email/html/xml). The M1 UTF-8 text formats
/// keep working: md/txt/csv/json/toml/yaml/log/eml pass through xberg's
/// text path unchanged.
pub const XBERG_EXTS: &[&str] = &[
    // UTF-8 text formats (M1 coverage preserved)
    "md", "txt", "log", "csv", "tsv", "json", "toml", "yaml", "yml", "eml",
    // pdf (native text layer)
    "pdf", // office (docx/pptx/odt/odp/rtf + legacy OLE containers)
    "docx", "pptx", "odt", "odp", "rtf", "msg", // excel (xlsx/xlsm/ods)
    "xlsx", "xlsm", "ods", // html/xml
    "html", "htm", "xhtml", "xml",
];

pub struct XbergExtractor;

/// xberg's public API is async-first; our pipeline seam is sync. Drive it
/// on a dedicated single-thread runtime instead of building one per file.
fn xberg_runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("xberg runtime")
    })
}

impl Extractor for XbergExtractor {
    fn name(&self) -> &'static str {
        "xberg"
    }

    fn extensions(&self) -> &'static [&'static str] {
        XBERG_EXTS
    }

    fn read_raw(&self, path: &Path) -> Result<RawDoc> {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !self.extensions().contains(&ext.as_str()) {
            return Err(HavenError::NotFound(format!(
                "unsupported format: {}",
                path.display()
            )));
        }
        let mut config = ExtractionConfig::default();
        // PRD 5.1: "clean Markdown and plain text" - markdown keeps tables
        // and headings for the downstream pipeline.
        config.output_format = OutputFormat::Markdown;
        // No OCR backend ships in this build; be explicit so an image-only
        // PDF answers "no text" fast instead of probing OCR paths.
        config.disable_ocr = true;
        let input = ExtractInput::from_uri(path.to_string_lossy().to_string());
        let result = xberg_runtime()
            .block_on(xberg::extract(input, &config))
            .map_err(|e| HavenError::Upstream(format!("xberg: {e}")))?;
        if result.results.is_empty() {
            let detail = result
                .errors
                .iter()
                .map(|e| format!("{e:?}"))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(HavenError::Upstream(format!(
                "xberg returned no document for {}: {detail}",
                path.display()
            )));
        }
        let doc = &result.results[0];
        debug!(
            path = %path.display(),
            mime = %doc.mime_type,
            bytes = doc.content.len(),
            "xberg extraction done"
        );
        Ok(RawDoc::new(doc.content.clone(), "xberg"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    #[test]
    fn pdf_fixture_extracts_legal_text() {
        let doc = XbergExtractor
            .read_raw(&fixture("sample.pdf"))
            .expect("pdf must extract through the native text layer");
        assert_eq!(doc.engine, "xberg");
        assert!(
            doc.text.contains("Article 1") && doc.text.contains("volonté générale"),
            "expected the legal fixture text, got: {}",
            doc.text
        );
    }

    #[test]
    fn docx_fixture_extracts_paragraphs() {
        let doc = XbergExtractor
            .read_raw(&fixture("sample.docx"))
            .expect("docx must extract");
        assert!(
            doc.text.contains("Conventions de pseudonymisation") && doc.text.contains("HAVEN"),
            "expected the docx fixture text, got: {}",
            doc.text
        );
    }

    #[test]
    fn plain_text_still_works_through_the_engine() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let p = tmp.path().join("note.txt");
        std::fs::write(&p, "du texte brut français").expect("write");
        let doc = XbergExtractor.read_raw(&p).expect("txt must extract");
        assert!(doc.text.contains("du texte brut"));
    }

    #[test]
    fn unsupported_format_errors_never_guesses() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let p = tmp.path().join("blob.bin");
        std::fs::write(&p, b"\x00\x01\x02").expect("write");
        let err = XbergExtractor
            .read_raw(&p)
            .expect_err("unknown extension must refuse");
        assert!(
            matches!(err, HavenError::NotFound(_)),
            "expected NotFound, got: {err}"
        );
    }

    #[test]
    fn pptx_fixture_extracts_slides() {
        let doc = XbergExtractor
            .read_raw(&fixture("sample.pptx"))
            .expect("pptx must extract");
        // Format gate (xberg 1.5.5): the pptx extractor surfaces slide
        // text and image references but not speaker notes, so notes
        // cannot reach the mirror through this engine. If a pinned
        // engine bump starts emitting notes, sanitize::screen plus
        // detection/tokenization treat them like any other slide text.
        assert!(
            doc.text.contains("Revue créancier Jean Dupont"),
            "expected the slide title, got: {}",
            doc.text
        );
        assert!(
            doc.text.contains("conteste la facture"),
            "expected the slide body, got: {}",
            doc.text
        );
        assert!(
            !doc.text.contains("Note interne"),
            "speaker notes must not surface (engine gate): {}",
            doc.text
        );
    }

    #[test]
    fn eml_fixture_extracts_body() {
        let doc = XbergExtractor
            .read_raw(&fixture("sample.eml"))
            .expect("eml must extract");
        assert!(
            doc.text.contains("Veuillez trouver"),
            "expected the email body, got: {}",
            doc.text
        );
    }

    #[test]
    fn html_fixture_extracts_body_text() {
        let doc = XbergExtractor
            .read_raw(&fixture("sample.html"))
            .expect("html must extract");
        assert!(
            doc.text.contains("Note interne - dossier Dupont"),
            "expected the HTML heading, got: {}",
            doc.text
        );
    }

    #[test]
    fn xlsx_with_embedded_image_extracts_without_bytes() {
        let doc = XbergExtractor
            .read_raw(&fixture("sample_with_image.xlsx"))
            .expect("xlsx with embedded image must extract");
        assert!(
            !doc.text.contains("HAVENFAKEIMAGEBYTES"),
            "embedded image bytes must never surface as text: {}",
            doc.text
        );
    }

    #[test]
    fn hostile_fixtures_are_refused_not_guessed() {
        // The binary .eml is text-sniffed by the engine rather than
        // refused; the mirror screening pass drops binary garbage
        // (covered by the sanitize unit tests and the formats
        // integration tests), so the engine-level refusal is asserted
        // for the zip containers here.
        for name in ["hostile.xlsx", "hostile.pptx"] {
            let err = XbergExtractor
                .read_raw(&fixture(name))
                .err()
                .unwrap_or_else(|| panic!("{name} must be refused"));
            assert!(
                matches!(err, HavenError::Upstream(_) | HavenError::NotFound(_)),
                "{name}: expected refusal error, got: {err}"
            );
        }
    }

    #[test]
    fn xlsx_fixture_extracts_table_as_markdown() {
        let doc = XbergExtractor
            .read_raw(&fixture("sample.xlsx"))
            .expect("xlsx must extract");
        assert!(
            doc.text.contains("Créancier") && doc.text.contains("Dettes"),
            "expected the sheet content, got: {}",
            doc.text
        );
    }
}
