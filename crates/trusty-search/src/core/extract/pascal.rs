//! Delphi / Object Pascal source decoding.
//!
//! Why: Delphi sources (`.pas`, `.dpr`, `.dpk`, `.inc`, `.dfm`) are often saved
//! in the Windows ANSI code page rather than UTF-8, so a `read_to_string` read
//! refused them and they never reached the index or `grep`. A `.dfm` form can
//! also be a binary resource stream, which has no text to index.
//! What: [`decode`] turns a Pascal-family file's bytes into indexable text:
//! UTF-16 with a BOM, UTF-8 as-is, anything else decoded as Windows-1252, and
//! a binary `.dfm` form or a NUL-heavy file of any Pascal extension as empty
//! text so it yields no chunks. Chunking stays the plain sliding window;
//! there is no Pascal grammar.
//! Test: the `tests` module below; `pascal_sources_are_read_as_text`
//! covers the read path the reindex, watcher and grep share.

/// Delphi / Object Pascal extensions this module decodes (lowercase, no dot).
pub const PASCAL_EXTS: &[&str] = &["pas", "dpr", "dpk", "inc", "dfm"];

/// Return `true` when `ext` (no leading dot, any case) is in [`PASCAL_EXTS`].
pub fn is_pascal_ext(ext: &str) -> bool {
    PASCAL_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

/// Code points for Windows-1252 bytes `0x80..=0x9F` (WHATWG encoding table;
/// the five undefined bytes map to the C1 control of the same value). Every
/// other byte maps to the code point of the same value, as in ISO-8859-1.
const CP1252_C1: [u16; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, //
    0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x008D, 0x017D, 0x008F, //
    0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, //
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178, //
];

/// Signature that opens a Delphi binary form stream.
const BINARY_FORM_SIGNATURE: &[u8] = b"TPF0";
/// Header of a Windows resource wrapping a binary form (`FF 0A 00`).
const RESOURCE_HEADER: [u8; 3] = [0xFF, 0x0A, 0x00];

/// Whether `bytes` is a binary form or other binary content, not text.
///
/// What: `true` for a resource header, a `TPF0` signature, or any NUL byte.
/// A text-form `.dfm` starts with `object`/`inherited` and has no NUL. Only
/// [`decode`] of a `.dfm` consults this; a source file is never dropped.
/// Test: `binary_forms_are_detected`.
pub fn is_binary_form(bytes: &[u8]) -> bool {
    bytes.starts_with(&RESOURCE_HEADER)
        || bytes.starts_with(BINARY_FORM_SIGNATURE)
        || bytes.contains(&0)
}

/// Whether more than one byte in [`NUL_HEAVY_ONE_IN`] is NUL.
///
/// Why: a binary file or BOM-less UTF-16 text (about half NUL when ASCII) has
/// no Windows-1252 reading, while a source with a stray NUL is still text.
/// Test: `binary_and_bomless_utf16_sources_decode_to_nothing`.
fn is_nul_heavy(bytes: &[u8]) -> bool {
    let nuls = bytes.iter().filter(|&&b| b == 0).count();
    nuls.saturating_mul(NUL_HEAVY_ONE_IN) > bytes.len()
}

/// A source is binary when NUL bytes exceed one in this many bytes.
const NUL_HEAVY_ONE_IN: usize = 8;

/// Decode a Pascal-family file's bytes to text for indexing and grep.
///
/// What: a UTF-16 LE/BE byte-order mark decodes the rest as UTF-16. Otherwise
/// a binary `.dfm` form (`ext` is the extension, any case) or a NUL-heavy file
/// of any Pascal extension becomes the empty string; valid UTF-8 (a leading
/// BOM stripped) is returned unchanged; anything else is decoded as
/// Windows-1252, which maps every byte, so this never fails. A source file
/// (`.pas`, `.dpr`, `.dpk`, `.inc`) keeps its text with a stray NUL (#13035
/// review).
/// Test: `utf8_is_kept`, `cp1252_is_decoded`, `binary_forms_decode_to_nothing`,
/// `utf16_with_bom_is_decoded`, `a_source_with_a_nul_keeps_its_text`,
/// `binary_and_bomless_utf16_sources_decode_to_nothing`.
pub fn decode(ext: &str, bytes: Vec<u8>) -> String {
    if let Some(text) = decode_utf16_bom(&bytes) {
        return text;
    }
    if ext.eq_ignore_ascii_case("dfm") && is_binary_form(&bytes) {
        return String::new();
    }
    // #13095: NUL-heavy bytes are binary or BOM-less UTF-16, never Windows-1252 text.
    if is_nul_heavy(&bytes) {
        return String::new();
    }
    match String::from_utf8(bytes) {
        Ok(text) => match text.strip_prefix('\u{FEFF}') {
            Some(rest) => rest.to_string(),
            None => text,
        },
        Err(err) => decode_cp1252(err.as_bytes()),
    }
}

/// Decode `bytes` as UTF-16 when it opens with a LE (`FF FE`) or BE (`FE FF`)
/// byte-order mark; `None` without one. Bad units and an odd trailing byte
/// become U+FFFD.
fn decode_utf16_bom(bytes: &[u8]) -> Option<String> {
    let (rest, little_endian) = match bytes {
        [0xFF, 0xFE, rest @ ..] => (rest, true),
        [0xFE, 0xFF, rest @ ..] => (rest, false),
        _ => return None,
    };
    let units = rest.chunks(2).map(|pair| match (pair, little_endian) {
        ([lo, hi], true) | ([hi, lo], false) => u16::from_le_bytes([*lo, *hi]),
        // An odd trailing byte: not a whole code unit.
        _ => 0xFFFD,
    });
    Some(
        char::decode_utf16(units)
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect(),
    )
}

/// Map each byte through Windows-1252.
fn decode_cp1252(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9F => char::from_u32(u32::from(CP1252_C1[usize::from(b - 0x80)]))
                .unwrap_or(char::REPLACEMENT_CHARACTER),
            _ => char::from(b),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_match_ignores_case() {
        for ext in ["pas", "PAS", "Dpr", "DPK", "inc", "dfm", "DFM"] {
            assert!(is_pascal_ext(ext), "{ext}");
        }
        for ext in ["rs", "txt", "pa", ""] {
            assert!(!is_pascal_ext(ext), "{ext}");
        }
    }

    #[test]
    fn utf8_is_kept() {
        let src = "unit Main;\n// café\n".as_bytes().to_vec();
        assert_eq!(decode("pas", src), "unit Main;\n// café\n");
        let bom = b"\xEF\xBB\xBFunit A;".to_vec();
        assert_eq!(decode("pas", bom), "unit A;");
    }

    #[test]
    fn cp1252_is_decoded() {
        // 0xE9 = e-acute, 0x80 = euro sign, 0x93/0x94 = curly double quotes.
        let src = b"// caf\xE9 \x80 \x93q\x94\nprocedure Go;".to_vec();
        assert_eq!(
            decode("pas", src),
            "// caf\u{E9} \u{20AC} \u{201C}q\u{201D}\nprocedure Go;"
        );
    }

    /// UTF-16 text is full of NUL bytes; with a BOM it decodes for every
    /// Pascal extension, forms included.
    #[test]
    fn utf16_with_bom_is_decoded() {
        let text = "unit Gr\u{FC}\u{DF}e;\r\nend.";
        let mut le = vec![0xFF, 0xFE];
        let mut be = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            le.extend_from_slice(&unit.to_le_bytes());
            be.extend_from_slice(&unit.to_be_bytes());
        }
        for ext in ["pas", "INC", "dfm"] {
            assert_eq!(decode(ext, le.clone()), text, "LE {ext}");
            assert_eq!(decode(ext, be.clone()), text, "BE {ext}");
        }
    }

    /// A source file with a stray NUL keeps its text; only a `.dfm` drops.
    #[test]
    fn a_source_with_a_nul_keeps_its_text() {
        let src = b"unit A;\n\x00procedure Go;\n".to_vec();
        for ext in ["pas", "DPR", "dpk", "inc"] {
            assert_eq!(
                decode(ext, src.clone()),
                "unit A;\n\0procedure Go;\n",
                "{ext}"
            );
        }
        assert_eq!(decode("dfm", src), "");
    }

    /// #13095: binary content and BOM-less UTF-16 yield no text and no chunks
    /// for every Pascal extension; UTF-8 source, with or without a BOM, still
    /// decodes unchanged.
    #[test]
    fn binary_and_bomless_utf16_sources_decode_to_nothing() {
        let text = "unit Main;\r\nprocedure Go;\r\nbegin\r\nend;\r\nend.\r\n";
        let mut le = Vec::new();
        let mut be = Vec::new();
        for unit in text.encode_utf16() {
            le.extend_from_slice(&unit.to_le_bytes());
            be.extend_from_slice(&unit.to_be_bytes());
        }
        // A compiled-unit-like blob: mostly NUL, with high bytes.
        let binary = b"PK\x03\x04\x00\x00\x00\x00\x8a\x9b\x00\x00\xc3\x00\x00\xff\
                       \x00\x00\x00\x01\x00\x00TUnit\x00\x00\x00\x00\x10\x00"
            .to_vec();
        for &ext in PASCAL_EXTS {
            for (label, bytes) in [("LE", &le), ("BE", &be), ("binary", &binary)] {
                let decoded = decode(ext, bytes.clone());
                assert_eq!(decoded, "", "{label} {ext}");
                let (chunks, _) = crate::core::chunker::chunk_ast(&format!("f.{ext}"), &decoded);
                assert!(chunks.is_empty(), "{label} {ext} must add no chunks");
            }
            assert_eq!(decode(ext, text.as_bytes().to_vec()), text, "UTF-8 {ext}");
            let mut bom = b"\xEF\xBB\xBF".to_vec();
            bom.extend_from_slice(text.as_bytes());
            assert_eq!(decode(ext, bom), text, "UTF-8 BOM {ext}");
        }
    }

    #[test]
    fn binary_forms_are_detected() {
        assert!(is_binary_form(b"\xFF\x0A\x00TFORM1\x00\x30\x10"));
        assert!(is_binary_form(b"TPF0\x06TForm1\x05Form1"));
        assert!(!is_binary_form(
            b"object Form1: TForm1\r\n  Left = 0\r\nend\r\n"
        ));
    }

    #[test]
    fn binary_forms_decode_to_nothing() {
        assert_eq!(
            decode("dfm", b"\xFF\x0A\x00TFORM1\x00\x30\x10".to_vec()),
            ""
        );
        assert_eq!(decode("DFM", b"TPF0\x06TForm1\x05Form1".to_vec()), "");
    }
}
