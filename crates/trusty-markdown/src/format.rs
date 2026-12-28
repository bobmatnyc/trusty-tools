//! Input formats and how one is chosen.
//!
//! Why: a path names its format by extension; stdin has no name, so its
//! bytes are sniffed, and a caller can always name the format outright.
//! What: [`Format`] lists the inputs this crate reads. [`Format::from_name`]
//! parses a name or extension, [`Format::from_path`] reads an extension,
//! and [`Format::sniff`] recognises PDF, Office ZIP, HTML and JSON bytes,
//! falling back to plain text. CSV is never sniffed: name it.
//! Test: `names_and_extensions_map_to_formats`, `bytes_are_sniffed`

use std::path::Path;

/// One input format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// PDF, through the converter worker.
    Pdf,
    /// Word, through the converter worker.
    Docx,
    /// PowerPoint, through the converter worker.
    Pptx,
    /// Excel; only in a build whose worker converts it (see the README).
    Xlsx,
    /// HTML, through the converter worker.
    Html,
    /// Comma-separated values, rendered as a Markdown table.
    Csv,
    /// JSON, passed through as UTF-8 text.
    Json,
    /// Markdown, passed through.
    Markdown,
    /// Plain text, passed through.
    Text,
}

impl Format {
    /// Every format, for help text and messages.
    pub const ALL: &[Format] = &[
        Format::Pdf,
        Format::Docx,
        Format::Pptx,
        Format::Xlsx,
        Format::Html,
        Format::Csv,
        Format::Json,
        Format::Markdown,
        Format::Text,
    ];

    /// The canonical name, also the worker's format name for worker formats.
    pub fn name(self) -> &'static str {
        match self {
            Format::Pdf => "pdf",
            Format::Docx => "docx",
            Format::Pptx => "pptx",
            Format::Xlsx => "xlsx",
            Format::Html => "html",
            Format::Csv => "csv",
            Format::Json => "json",
            Format::Markdown => "markdown",
            Format::Text => "text",
        }
    }

    /// Whether the converter worker converts this format.
    pub fn uses_worker(self) -> bool {
        matches!(
            self,
            Format::Pdf | Format::Docx | Format::Pptx | Format::Xlsx | Format::Html
        )
    }

    /// The format a name or extension stands for, case-insensitively.
    pub fn from_name(name: &str) -> Option<Format> {
        Some(match name.to_ascii_lowercase().as_str() {
            "pdf" => Format::Pdf,
            "docx" => Format::Docx,
            "pptx" => Format::Pptx,
            "xlsx" => Format::Xlsx,
            "html" | "htm" | "xhtml" => Format::Html,
            "csv" => Format::Csv,
            "json" => Format::Json,
            "md" | "markdown" => Format::Markdown,
            "txt" | "text" => Format::Text,
            _ => return None,
        })
    }

    /// The format `path`'s extension names, if any.
    pub fn from_path(path: &Path) -> Option<Format> {
        path.extension()
            .and_then(|e| e.to_str())
            .and_then(Format::from_name)
    }

    /// Recognises a format from content: `%PDF-`, an Office ZIP (by its
    /// `word/`, `ppt/` or `xl/` part names), HTML, JSON; else plain text.
    pub fn sniff(bytes: &[u8]) -> Format {
        if bytes.starts_with(b"%PDF-") {
            return Format::Pdf;
        }
        if bytes.starts_with(b"PK\x03\x04") {
            // ZIP part names are stored uncompressed in the local headers.
            for (part, format) in [
                (&b"word/"[..], Format::Docx),
                (b"ppt/", Format::Pptx),
                (b"xl/", Format::Xlsx),
            ] {
                if contains(bytes, part) {
                    return format;
                }
            }
        }
        let head = &bytes[..bytes.len().min(512)];
        let head = String::from_utf8_lossy(head).to_ascii_lowercase();
        let lead = head.trim_start_matches('\u{feff}').trim_start();
        if lead.starts_with("<!doctype html") || lead.starts_with("<html") {
            return Format::Html;
        }
        if (lead.starts_with('{') || lead.starts_with('['))
            && serde_json::from_slice::<serde_json::Value>(bytes).is_ok()
        {
            return Format::Json;
        }
        Format::Text
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_extensions_map_to_formats() {
        for format in Format::ALL {
            assert_eq!(Format::from_name(format.name()), Some(*format));
        }
        assert_eq!(Format::from_path(Path::new("a/B.HTM")), Some(Format::Html));
        assert_eq!(Format::from_path(Path::new("x.md")), Some(Format::Markdown));
        assert_eq!(Format::from_path(Path::new("x.doc")), None);
        assert_eq!(Format::from_path(Path::new("noext")), None);
    }

    #[test]
    fn bytes_are_sniffed() {
        assert_eq!(Format::sniff(b"%PDF-1.7\n"), Format::Pdf);
        assert_eq!(
            Format::sniff(b"PK\x03\x04....ppt/slides/slide1.xml"),
            Format::Pptx
        );
        assert_eq!(
            Format::sniff(b"PK\x03\x04....word/document.xml"),
            Format::Docx
        );
        assert_eq!(Format::sniff(b"  <!DOCTYPE html><p>x"), Format::Html);
        assert_eq!(Format::sniff(br#"{"a": 1}"#), Format::Json);
        assert_eq!(Format::sniff(b"{not json"), Format::Text);
        assert_eq!(Format::sniff(b"a,b\n1,2\n"), Format::Text);
    }
}
