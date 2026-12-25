//! Text decoding and the CSV-to-table renderer.
//!
//! Why: text and CSV files are read here, not by the worker. CSV exported
//! from Japanese Excel is often Shift_JIS (CP932), which MarkItDown reads.
//! What: [`decode`] turns bytes into text: a BOM (UTF-8 or UTF-16) wins,
//! then strict UTF-8, then strict Shift_JIS (WHATWG, which is CP932). A
//! Shift_JIS reading that looks like Latin-1 is refused as ambiguous
//! ([`latin1_signature`]), never returned as a clean success. Anything else
//! is [`crate::Error::Decode`]. [`csv_table`] renders CSV as a GitHub
//! Markdown table, first row as header.
//! Test: `utf8_and_bom_decode`, `shift_jis_decodes`, `latin1_is_refused`,
//! `latin1_that_parses_as_shift_jis_is_ambiguous`,
//! `csv_becomes_a_table`, `cells_are_escaped_and_rows_padded`

use encoding_rs::{Encoding, SHIFT_JIS};

use crate::Error;

/// Decodes `bytes` as described in the module doc.
pub fn decode(bytes: &[u8]) -> Result<String, Error> {
    if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        return encoding
            .decode_without_bom_handling_and_without_replacement(&bytes[bom..])
            .map(|t| t.into_owned())
            .ok_or_else(|| Error::Decode(format!("invalid {} after its BOM", encoding.name())));
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.to_string());
    }
    if let Some(text) = SHIFT_JIS.decode_without_bom_handling_and_without_replacement(bytes) {
        // #13950 review: a clean Shift_JIS parse of Latin-1 is garbage.
        if let Some(why) = latin1_signature(&text) {
            return Err(Error::Decode(format!(
                "ambiguous encoding: not UTF-8; it parses as Shift_JIS but {why}, \
                 as Latin-1 text does; convert it to UTF-8"
            )));
        }
        return Ok(text.into_owned());
    }
    let at = std::str::from_utf8(bytes)
        .err()
        .map_or(0, |e| e.valid_up_to());
    Err(Error::Decode(format!(
        "not UTF-8 (invalid byte at {at}), UTF-16 with a BOM, or Shift_JIS"
    )))
}

/// Why (#13950 review): Latin-1 accented letters often parse as Shift_JIS
/// (`Mélange` → `M駘ange`) with no decode error.
/// What: names the first sign that a Shift_JIS reading is really Latin-1:
/// half-width katakana (Latin-1 0xC0–0xDF), a private-use character, or a
/// non-ASCII character with an ASCII letter on both sides (an accent inside
/// a word). #13950 delta review: one side is not enough, so CP932 such as
/// `ID番号`, `Excel形式` and `A社` converts.
/// Test: `latin1_that_parses_as_shift_jis_is_ambiguous`, `shift_jis_decodes`,
/// `kanji_after_a_latin_letter_decodes`
fn latin1_signature(text: &str) -> Option<&'static str> {
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if ('\u{FF61}'..='\u{FF9F}').contains(&c) {
            return Some("it holds half-width katakana");
        }
        if ('\u{E000}'..='\u{F8FF}').contains(&c) {
            return Some("it holds private-use characters");
        }
        let letter = |j: Option<usize>| {
            j.and_then(|j| chars.get(j))
                .is_some_and(char::is_ascii_alphabetic)
        };
        if !c.is_ascii() && letter(i.checked_sub(1)) && letter(Some(i + 1)) {
            return Some("a non-ASCII character sits between Latin letters");
        }
    }
    None
}

/// Renders CSV `text` as a Markdown table; the first record is the header.
/// Rows shorter than the widest are padded with empty cells. An empty input
/// renders as an empty string.
pub fn csv_table(text: &str) -> Result<String, Error> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(text.as_bytes());
    let mut rows: Vec<Vec<String>> = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|e| Error::Csv(e.to_string()))?;
        rows.push(record.iter().map(cell).collect());
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return Ok(String::new());
    }
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        out.push('|');
        for c in 0..width {
            out.push(' ');
            out.push_str(row.get(c).map_or("", String::as_str));
            out.push_str(" |");
        }
        out.push('\n');
        if i == 0 {
            out.push('|');
            out.push_str(&" --- |".repeat(width));
            out.push('\n');
        }
    }
    Ok(out)
}

/// One cell, safe inside a table row: `|` escaped, line breaks as `<br>`.
fn cell(raw: &str) -> String {
    raw.trim()
        .replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_and_bom_decode() {
        assert_eq!(decode("café".as_bytes()).unwrap(), "café");
        assert_eq!(decode(b"\xEF\xBB\xBFhi").unwrap(), "hi");
        assert_eq!(decode(b"\xFF\xFEh\x00i\x00").unwrap(), "hi");
    }

    #[test]
    fn shift_jis_decodes() {
        // "名前,年齢" and the CP932 extension kanji 髙 (0xEEE0).
        let bytes = b"\x96\xbc\x91\x4f,\x94\x4e\x97\xee\r\n\xee\xe0";
        assert_eq!(decode(bytes).unwrap(), "名前,年齢\r\n髙");
    }

    #[test]
    fn latin1_is_refused() {
        // "Ça va" in Latin-1: 0xC7 reads as half-width katakana in Shift_JIS.
        let err = decode(b"\xC7a va").unwrap_err();
        assert_eq!(err.kind(), "invalid_text");
    }

    // #13950 review: Latin-1 that decodes cleanly as Shift_JIS ("Mélange" is
    // "M駘ange") must not come back as a clean success.
    #[test]
    fn latin1_that_parses_as_shift_jis_is_ambiguous() {
        for latin1 in [&b"M\xe9lange"[..], b"Pr\xe9sident, R\xe9mi", b"Cr\xe8me"] {
            let err = decode(latin1).unwrap_err();
            assert_eq!(err.kind(), "invalid_text");
            assert!(err.to_string().contains("ambiguous"), "{err}");
        }
    }

    // #13950 delta review: CP932 with kanji right after a Latin letter.
    #[test]
    fn kanji_after_a_latin_letter_decodes() {
        let cases: [(&[u8], &str); 3] = [
            (b"ID\x94\xd4\x8d\x86", "ID番号"),
            (b"Excel\x8c\x60\x8e\xae", "Excel形式"),
            (b"A\x8e\xd0", "A社"),
        ];
        for (bytes, want) in cases {
            assert_eq!(decode(bytes).unwrap(), want);
        }
    }

    #[test]
    fn csv_becomes_a_table() {
        let md = csv_table("name,age\r\nSato,30\r\n").unwrap();
        assert_eq!(md, "| name | age |\n| --- | --- |\n| Sato | 30 |\n");
        assert_eq!(csv_table("").unwrap(), "");
    }

    #[test]
    fn cells_are_escaped_and_rows_padded() {
        let md = csv_table("a,b,c\n\"x|y\",\"two\nlines\"\n").unwrap();
        assert_eq!(
            md,
            "| a | b | c |\n| --- | --- | --- |\n| x\\|y | two<br>lines |  |\n"
        );
    }
}
