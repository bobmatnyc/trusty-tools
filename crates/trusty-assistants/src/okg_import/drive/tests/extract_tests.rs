//! Tests of the text of a document. Every text is invented. #14482

use trusty_search::core::extract::ExtractError;

use super::super::worker::{raw_text, reason};
use super::*;

/// No reader at all: what is decoded here needs none.
fn none() -> Reader {
    Reader {
        program: "/no/such/reader".into(),
        args: Vec::new(),
        limit: std::time::Duration::ZERO,
        memory_mb: 0,
    }
}

include!("pdf.rs");

#[tokio::test]
async fn a_text_file_is_decoded_or_refused() {
    let utf16 = b"\xff\xfeH\0i\0".to_vec();
    for (bytes, want) in [
        (b"Hi \r\n\r\n\r\nthere\x07\n".to_vec(), Ok("Hi\n\nthere")),
        (b"\xef\xbb\xbfHi".to_vec(), Ok("Hi")),
        (utf16, Ok("Hi")),
        (Vec::new(), Err(NO_TEXT)),
        (b" \n\t\n".to_vec(), Err(NO_TEXT)),
        (b"caf\xe9".to_vec(), Err(DAMAGED)),
        (b"a\0b".to_vec(), Err(DAMAGED)),
    ] {
        let got = text_of(&none(), DocKind::Text, bytes.clone()).await;
        let want = want.map(String::from).map_err(Bad::Held);
        assert_eq!(got, want, "{bytes:?}");
    }
}

#[tokio::test]
async fn a_long_text_is_cut_at_a_whole_character() {
    let short = "\u{e9}".repeat(MAX_TEXT / 2 - 1);
    let got = text_of(&none(), DocKind::GoogleDoc, short.clone().into_bytes()).await;
    assert_eq!(got, Ok(short));
    // One byte first, so the limit falls into a character.
    for long in [
        format!("a{}", "\u{e9}".repeat(MAX_TEXT)),
        "a line\n".repeat(MAX_TEXT),
    ] {
        let got = text_of(&none(), DocKind::GoogleDoc, long.clone().into_bytes()).await;
        let got = got.unwrap();
        let kept = got.strip_suffix(CUT).unwrap().trim_end();
        assert!(kept.len() <= MAX_TEXT && kept.len() > MAX_TEXT - 8);
        assert!(long.starts_with(kept));
    }
}

/// The raw text of `bytes` as the child process reads them.
fn raw(ending: &str, bytes: &[u8]) -> Result<String, &'static str> {
    let mut file = tempfile::Builder::new().suffix(ending).tempfile().unwrap();
    file.write_all(bytes).unwrap();
    raw_text(file.path())
}

#[tokio::test]
async fn a_pdf_or_office_file_gives_its_text_or_a_reason() {
    let got = raw(".pdf", &pdf(Some("Boat plan"))).unwrap();
    assert!(got.contains("Boat plan"));
    assert_eq!(ready(&raw(".pdf", &pdf(None)).unwrap()), Err(NO_TEXT));
    assert_eq!(raw(".pdf", b"no pdf at all"), Err(DAMAGED));
    let locked = ExtractError::Pdf("the file is encrypted".into());
    assert_eq!(reason(&locked), PASSWORD);
    for (kind, ending) in [
        (DocKind::Docx, ".docx"),
        (DocKind::Xlsx, ".xlsx"),
        (DocKind::Pptx, ".pptx"),
    ] {
        assert_eq!(raw(ending, b"PK no archive"), Err(DAMAGED), "{ending}");
        // A locked one is known without a reader.
        let got = text_of(&none(), kind, OLD_OFFICE.to_vec()).await;
        assert_eq!(got, Err(Bad::Held(PASSWORD)), "{kind:?}");
    }
}
