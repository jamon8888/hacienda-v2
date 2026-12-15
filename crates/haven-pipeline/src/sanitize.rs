//! HCV2-13 fail-closed screening of extracted text (issue #14).
//!
//! The extraction engines (xberg) hand back one text blob per document.
//! For spreadsheet, presentation, email and HTML matter files that blob
//! can carry structural artifacts that must never reach the agent mirror:
//! - embedded images (markdown `![...](...)`, HTML `<img>`, `data:image…`
//!   and `cid:` URIs) and attachment payloads (base64 bodies, `data:…`
//!   URIs, `file://` paths) — replaced by withheld stubs, never copied;
//! - email header blocks (`From:`, `To:`, `Subject:`, `Message-ID:`, …)
//!   and attachment boilerplate (`Content-Disposition:`, …) — dropped;
//! - HTML chrome (comments, `<meta>` metadata, `<script>`/`<style>`).
//!
//! What remains — cell values and comments, sheet names, slide text and
//! speaker notes, body prose — is ordinary text and flows through the
//! usual detection + tokenization path in `Pipeline::build_mirror`, so
//! any person/IBAN/email inside it is pseudonymized like any other
//! document. Screening is applied to the raw text *before* detection,
//! tokenization and the trusted clean store, so every downstream copy
//! (mirror, clean store, facts, index) sees only the screened text.
//!
//! Anything this module cannot classify as safe text simply does not
//! appear: the worst case is an empty string, which the mirror builder
//! quarantines as `extraction_low_confidence`.

use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

/// Stub replacing an embedded image wherever the extractor surfaces one.
pub const IMAGE_STUB: &str = "[Image content withheld by Hacienda.]";
/// Stub replacing attachment bytes wherever the extractor surfaces them.
pub const ATTACHMENT_STUB: &str = "[Attachment content withheld by Hacienda.]";

/// Extensions of binary/document containers this workspace refuses to
/// extract: executables, archives, macro-enabled Office formats and
/// Apple iWork packages. The mirror builder quarantines them with reason
/// `unsupported_format` — fail closed, with a steward-facing status,
/// instead of silently skipping them.
const UNSUPPORTED_DOC_EXTS: &[&str] = &[
    "exe", "dll", "so", "dylib", "com", "msi", "bin", "dmg", "iso", "img", "jar", "class", "zip",
    "rar", "7z", "tar", "gz", "bz2", "xz", "tgz", "swf", "docm", "xlsb", "ppsm", "potm", "xlam",
    "pages", "numbers", "key", "epub", "mobi", "svg", "avif", "ico", "cur",
];

/// Whether `path` is a document/container type the mirror must quarantine
/// as unsupported rather than extract or silently skip.
pub fn is_unsupported_document(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| UNSUPPORTED_DOC_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Screen one extracted text blob for mirror publication. The passes are
/// deliberately conservative: structural artifacts are removed or stubbed,
/// everything else passes through unchanged.
pub fn screen(text: &str) -> String {
    // Fail closed on binary garbage: some engines text-sniff hostile
    // containers instead of refusing them. A NUL byte, or a noticeable
    // share of replacement/control characters, means this is not text —
    // return empty so the mirror builder quarantines the document.
    if looks_binary(text) {
        return String::new();
    }
    let mut out = strip_html_chrome(text);
    out = replace_media_uris(&out);
    out = strip_email_header_block(&out);
    out = strip_base64_blobs(&out);
    out
}

fn looks_binary(text: &str) -> bool {
    if text.contains('\0') {
        return true;
    }
    let total = text.chars().count();
    if total == 0 {
        return false;
    }
    let bad = text
        .chars()
        .filter(|c| *c == '\u{fffd}' || (c.is_control() && !matches!(c, '\n' | '\r' | '\t')))
        .count();
    // More than ~5% replacement/control characters: not prose.
    bad * 20 > total
}

fn html_comment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").expect("static regex"))
}

fn html_script_style_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?si)<(script|style)\b[^>]*>.*?</(script|style)\s*>").expect("static regex")
    })
}

fn html_meta_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)<meta\b[^>]*>").expect("static regex"))
}

fn html_img_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)<img\b[^>]*>").expect("static regex"))
}

fn markdown_image_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("static regex"))
}

fn data_image_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\bdata:image/[^\s\"'<>\)\]]+"#).expect("static regex"))
}

fn data_uri_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\bdata:[^\s\"'<>\)\]]+"#).expect("static regex"))
}

fn cid_uri_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\bcid:[^\s\"'<>\)\]]+"#).expect("static regex"))
}

fn file_uri_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\bfile://[^\s\"'<>\)\]]+"#).expect("static regex"))
}

fn long_base64_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z0-9+/]{120,}={0,2}").expect("static regex"))
}

/// Remove HTML comments, script/style blocks and `<meta>` metadata, and
/// replace `<img>` tags with the withheld-image stub.
fn strip_html_chrome(text: &str) -> String {
    let mut out = html_comment_re().replace_all(text, "").into_owned();
    out = html_script_style_re().replace_all(&out, "").into_owned();
    out = html_meta_re().replace_all(&out, "").into_owned();
    out = html_img_re().replace_all(&out, IMAGE_STUB).into_owned();
    out
}

/// Replace markdown images, `data:`/`cid:`/`file://` URIs with stubs (or a
/// harmless fragment for `cid:` link targets).
fn replace_media_uris(text: &str) -> String {
    let mut out = markdown_image_re()
        .replace_all(text, IMAGE_STUB)
        .into_owned();
    out = data_image_re().replace_all(&out, IMAGE_STUB).into_owned();
    out = data_uri_re()
        .replace_all(&out, ATTACHMENT_STUB)
        .into_owned();
    out = cid_uri_re().replace_all(&out, "#").into_owned();
    out = file_uri_re()
        .replace_all(&out, ATTACHMENT_STUB)
        .into_owned();
    out
}

/// Email header field names. A leading block of such lines (the classic
/// RFC 5322 header section, including folded continuation lines) is
/// dropped wholesale: sender/recipient names, subjects and message ids
/// are metadata, not matter content.
const HEADER_FIELDS: &[&str] = &[
    "from",
    "to",
    "cc",
    "bcc",
    "reply-to",
    "sender",
    "subject",
    "date",
    "message-id",
    "mime-version",
    "content-type",
    "content-disposition",
    "content-transfer-encoding",
    "in-reply-to",
    "references",
    "return-path",
    "received",
    "x-mailer",
    "x-originating-ip",
];

fn header_field_name(line: &str) -> Option<String> {
    // Handles plain `From:` and the markdown rendering `**From**:` /
    // `**From:**` that extractors produce for .eml files.
    let trimmed = line.trim_start_matches(['*', '_', '#', ' ', '\t']);
    let (name, _) = trimmed.split_once(':')?;
    let name = name
        .trim_end_matches(['*', '_'])
        .trim()
        .to_ascii_lowercase();
    if HEADER_FIELDS.contains(&name.as_str()) {
        Some(name)
    } else {
        None
    }
}

/// Markdown-emphasized header line (`**Subject**: …`): structural in any
/// extracted document, never prose, so it is dropped wherever it appears.
fn is_md_header(line: &str) -> bool {
    let trimmed = line.trim_start();
    (trimmed.starts_with("**") || trimmed.starts_with("__")) && header_field_name(line).is_some()
}

fn is_attachment_boilerplate(line: &str) -> bool {
    header_field_name(line).is_some_and(|name| {
        matches!(
            name.as_str(),
            "content-type" | "content-disposition" | "content-transfer-encoding" | "mime-version"
        )
    })
}

fn strip_email_header_block(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    // Locate the first non-empty line; only a leading header block of at
    // least two header lines is treated as an email header section.
    let start = lines.iter().position(|l| !l.trim().is_empty()).unwrap_or(0);
    let mut header_count = 0usize;
    let mut idx = start;
    while idx < lines.len() {
        let line = lines[idx];
        if line.trim().is_empty() {
            break;
        }
        // Folded continuation of the previous header line.
        if (line.starts_with(' ') || line.starts_with('\t')) && header_count > 0 {
            idx += 1;
            continue;
        }
        if header_field_name(line).is_some() {
            header_count += 1;
            idx += 1;
            continue;
        }
        break;
    }
    let drop_prefix = header_count >= 2;
    let mut out: Vec<&str> = Vec::with_capacity(lines.len());
    let mut in_attachments = false;
    for (i, line) in lines.iter().enumerate() {
        if drop_prefix && i >= start && i < idx {
            continue;
        }
        if in_attachments {
            if line.trim().is_empty() || is_attachment_entry(line) {
                continue;
            }
            in_attachments = false;
        }
        if is_attachments_header(line) {
            in_attachments = true;
            continue;
        }
        // Markdown-rendered header lines are structural wherever they
        // appear; plain ones are only dropped in the leading block above.
        if is_md_header(line) {
            continue;
        }
        // Attachment boilerplate is dropped wherever it surfaces; the
        // base64 payload pass below stubs the bytes that follow it.
        if is_attachment_boilerplate(line) {
            continue;
        }
        out.push(line);
    }
    let mut joined = out.join("\n");
    if text.ends_with('\n') && !joined.is_empty() {
        joined.push('\n');
    }
    joined
}

/// `Attachments:` / `**Attachments**:` listing header as rendered by
/// extractors for .eml files.
fn is_attachments_header(line: &str) -> bool {
    let trimmed = line.trim().trim_start_matches(['*', '_']);
    let lower = trimmed.to_ascii_lowercase();
    for key in ["attachments", "attachment"] {
        if let Some(rest) = lower.strip_prefix(key) {
            let rest = rest.trim_start_matches('*');
            if rest.starts_with(':') || rest.trim().is_empty() {
                return true;
            }
        }
    }
    false
}

/// Attachment extensions whose bare filenames, listed under an
/// `Attachments:` header, are dropped rather than mirrored.
const ATTACH_EXTS: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "gif", "webp", "tif", "tiff", "bmp", "heic", "svg", "doc", "docx",
    "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "zip", "rar", "7z", "tar", "gz",
    "exe", "dll", "bin", "msg", "eml", "txt", "csv",
];

/// One attachment listing entry: `name.pdf (55B)` or a bare filename.
fn is_attachment_entry(line: &str) -> bool {
    let trimmed = line.trim().trim_start_matches(['-', '*', ' ']);
    if trimmed.is_empty() {
        return false;
    }
    // `name (55B)` / `name (1.2 MB)` shape.
    if trimmed.ends_with(')') {
        if let Some(open) = trimmed.rfind('(') {
            let inner = trimmed[open + 1..trimmed.len() - 1].trim();
            if is_size_text(inner) {
                return true;
            }
        }
    }
    // Bare filename ending in a document/binary extension.
    let lower = trimmed.to_ascii_lowercase();
    ATTACH_EXTS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
}

fn is_size_text(text: &str) -> bool {
    let text = text.trim();
    let split = text
        .char_indices()
        .find(|(_, c)| c.is_ascii_alphabetic())
        .map(|(i, _)| i);
    let Some(split) = split else { return false };
    let (number, unit) = text.split_at(split);
    let number = number.trim();
    let unit = unit.trim();
    !number.is_empty()
        && number
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == ',')
        && number.chars().any(|c| c.is_ascii_digit())
        && matches!(
            unit,
            "B" | "KB" | "MB" | "GB" | "TB" | "b" | "kb" | "mb" | "gb" | "tb"
        )
}

/// Stub long unspaced base64 runs and blocks of pure-base64 lines (the
/// shape MIME attachment payloads take once an extractor surfaces them).
/// Prose lines contain spaces and are never touched.
fn strip_base64_blobs(text: &str) -> String {
    let joined = long_base64_re()
        .replace_all(text, ATTACHMENT_STUB)
        .into_owned();
    let mut out: Vec<String> = Vec::new();
    let mut in_blob = false;
    for line in joined.lines() {
        if is_pure_base64_line(line) {
            if !in_blob {
                out.push(ATTACHMENT_STUB.to_string());
                in_blob = true;
            }
            continue;
        }
        in_blob = false;
        out.push(line.to_string());
    }
    let mut result = out.join("\n");
    if joined.ends_with('\n') && !result.is_empty() {
        result.push('\n');
    }
    result
}

fn is_pure_base64_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 64 || trimmed.contains(' ') || trimmed.contains('\t') {
        return false;
    }
    let b64 = trimmed
        .bytes()
        .filter(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/' || *b == b'=')
        .count();
    trimmed.len() - b64 == 0 && trimmed.bytes().any(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn images_become_stubs_and_payloads_vanish() {
        let text = "Before ![photo passeport](cid:photo1) middle \
                    <img src=\"data:image/png;base64,iVBORw0KGgo=\"> after\n\
                    data:image/png;base64,AAAA BBBB \
                    data:application/pdf;base64,JVBERi0xLjQ= tail";
        let out = screen(text);
        assert!(out.contains(IMAGE_STUB), "missing image stub: {out}");
        assert!(
            out.contains(ATTACHMENT_STUB),
            "missing attachment stub: {out}"
        );
        for leaked in [
            "data:image",
            "data:application",
            "cid:",
            "iVBORw0",
            "JVBERi",
        ] {
            assert!(!out.contains(leaked), "leaked {leaked:?}: {out}");
        }
        assert!(out.contains("Before") && out.contains("tail"), "{out}");
    }

    #[test]
    fn html_chrome_is_removed_but_body_survives() {
        let html = "<html><head><title>T</title>\
                    <meta name=\"author\" content=\"Jean Dupont\">\
                    <script>alert(1)</script><style>p{}</style></head>\
                    <body><!-- internal note --><h1>Dossier</h1>\
                    <p>Le client conteste la facture.</p>\
                    <img src=\"photo.png\" alt=\"passeport\"></body></html>";
        let out = screen(html);
        for leaked in [
            "meta",
            "script",
            "style",
            "internal note",
            "Jean Dupont",
            "photo.png",
        ] {
            assert!(!out.contains(leaked), "leaked {leaked:?}: {out}");
        }
        assert!(
            out.contains("Dossier") && out.contains("conteste la facture"),
            "{out}"
        );
        assert!(out.contains(IMAGE_STUB), "{out}");
    }

    #[test]
    fn email_headers_and_attachment_boilerplate_are_dropped() {
        let eml = "From: Jean Dupont <jean@example.fr>\n\
                   To: Claire Martin <claire@example.fr>\n\
                   Subject: Dossier Dupont\n\
                   Message-ID: <abc123@example.fr>\n\
                   MIME-Version: 1.0\n\
                   Content-Type: multipart/mixed; boundary=\"B\"\n\
                   \n\
                   Bonjour, veuillez trouver le RIB ci-joint.\n\
                   Content-Disposition: attachment; filename=\"rib.pdf\"\n";
        let out = screen(eml);
        for leaked in [
            "From:",
            "To:",
            "Subject:",
            "Message-ID",
            "abc123@example.fr",
            "jean@example.fr",
            "claire@example.fr",
            "Content-Disposition",
            "rib.pdf",
            "multipart/mixed",
        ] {
            assert!(!out.contains(leaked), "leaked {leaked:?}: {out}");
        }
        assert!(out.contains("veuillez trouver le RIB"), "{out}");
    }

    #[test]
    fn markdown_email_headers_and_attachment_listing_are_dropped() {
        // Shape produced by the xberg .eml renderer.
        let eml = "**Subject**: Dossier Dupont - piece jointe RIB\n\n\
                   **From**: Jean Dupont <<Email_0>>\n\n\
                   **To**: <Email_1>\n\n\
                   **Message-ID**: <Email_2>\n\n\
                   Bonjour Maitre Martin,\n\n\
                   Veuillez trouver ci-joint le RIB.\n\n\
                   Attachments:\n\n\
                   rib-jean-dupont.pdf (55B)\n";
        let out = screen(eml);
        for leaked in [
            "Subject",
            "Dossier Dupont - piece jointe RIB",
            "Jean Dupont",
            "Message-ID",
            "Email_0",
            "rib-jean-dupont.pdf",
            "Attachments:",
            "(55B)",
        ] {
            assert!(!out.contains(leaked), "leaked {leaked:?}: {out}");
        }
        assert!(out.contains("Veuillez trouver ci-joint le RIB"), "{out}");
    }

    #[test]
    fn base64_attachment_block_is_stubbed() {
        let blob =
            "QUJDREVGR0hJSktMTU5PUFFSU1RVVldZWVphYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3ODk=";
        let text = format!("Intro line.\n{blob}\n{blob}\nOutro line.");
        let out = screen(&text);
        assert!(!out.contains("QUJDREVGR0"), "{out}");
        assert!(out.contains(ATTACHMENT_STUB), "{out}");
        assert!(
            out.contains("Intro line.") && out.contains("Outro line."),
            "{out}"
        );
    }

    #[test]
    fn binary_garbage_screens_to_empty() {
        let garbage = "\u{0}\u{1}\u{2} not an email \u{fffd}\u{fffd} \u{89}PNG";
        assert_eq!(screen(garbage), "");
        let mostly_replacement = "\u{fffd}".repeat(40) + "bonjour";
        assert_eq!(screen(&mostly_replacement), "");
    }

    #[test]
    fn ordinary_prose_is_untouched() {
        let text = "# Article 1\n\nLa volonté générale s'exprime par la loi.\n\
                    Le créancier demande le paiement de 12 000 EUR.\n";
        assert_eq!(screen(text), text);
    }

    #[test]
    fn unsupported_containers_are_flagged() {
        for p in ["a.exe", "a.zip", "a.docm", "a.pages", "a.svg", "dir/a.bin"] {
            assert!(is_unsupported_document(Path::new(p)), "{p}");
        }
        for p in ["a.txt", "a.md", "a.png", "a.pdf", "noext"] {
            assert!(!is_unsupported_document(Path::new(p)), "{p}");
        }
    }
}
