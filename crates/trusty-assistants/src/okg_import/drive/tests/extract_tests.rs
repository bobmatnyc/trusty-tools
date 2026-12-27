//! Tests of the text of a document. Every text is invented. #14482

use super::*;

/// A PDF of one page that shows `text`, or nothing.
pub(crate) fn pdf(text: Option<&str>) -> Vec<u8> {
    let show = text.map_or(String::new(), |t| {
        format!("BT /F1 24 Tf 10 100 Td ({t}) Tj ET")
    });
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> \
         /MediaBox [0 0 200 200] /Contents 5 0 R >>"
            .to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!("<< /Length {} >>\nstream\n{show}\nendstream", show.len()),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut table = String::from("xref\n0 6\n0000000000 65535 f \n");
    for (at, object) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{object}\nendobj\n", at + 1);
    }
    let start = out.len();
    out += &format!("{table}trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{start}\n%%EOF");
    out.into_bytes()
}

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
        let got = text_of(DocKind::Text, bytes.clone()).await;
        assert_eq!(got.as_deref(), want.as_ref().map(|w| *w), "{bytes:?}");
    }
}

#[tokio::test]
async fn a_long_text_is_cut_at_a_whole_character() {
    let short = "\u{e9}".repeat(MAX_TEXT / 2 - 1);
    let got = text_of(DocKind::GoogleDoc, short.clone().into_bytes()).await;
    assert_eq!(got, Ok(short));
    // One byte first, so the limit falls into a character.
    for long in [
        format!("a{}", "\u{e9}".repeat(MAX_TEXT)),
        "a line\n".repeat(MAX_TEXT),
    ] {
        let got = text_of(DocKind::GoogleDoc, long.clone().into_bytes()).await;
        let got = got.unwrap();
        let kept = got.strip_suffix(CUT).unwrap().trim_end();
        assert!(kept.len() <= MAX_TEXT && kept.len() > MAX_TEXT - 8);
        assert!(long.starts_with(kept));
    }
}

#[tokio::test]
async fn a_pdf_gives_its_text_or_a_reason() {
    let got = text_of(DocKind::Pdf, pdf(Some("Boat plan"))).await;
    assert!(got.unwrap().contains("Boat plan"));
    assert_eq!(text_of(DocKind::Pdf, pdf(None)).await, Err(NO_TEXT));
    let none = b"no pdf at all".to_vec();
    assert_eq!(text_of(DocKind::Pdf, none).await, Err(DAMAGED));
}

#[tokio::test]
async fn an_office_file_that_is_none_or_is_locked_gives_a_reason() {
    for kind in [DocKind::Docx, DocKind::Xlsx, DocKind::Pptx] {
        let got = text_of(kind, b"PK no archive".to_vec()).await;
        assert_eq!(got, Err(DAMAGED), "{kind:?}");
        let got = text_of(kind, OLD_OFFICE.to_vec()).await;
        assert_eq!(got, Err(PASSWORD), "{kind:?}");
    }
}

#[tokio::test]
async fn a_hanging_or_crashing_reader_costs_one_file() {
    let long = Duration::from_secs(60);
    let got = apart(PathBuf::new(), Duration::from_millis(20), move |_| {
        std::thread::sleep(long);
        Ok(String::new())
    });
    assert_eq!(got.await, Err(TOO_LONG));
    let got = apart(PathBuf::new(), long, |_| panic!("a line of the document"));
    assert_eq!(got.await, Err(DAMAGED));
    let locked = ExtractError::Pdf("the file is encrypted".into());
    let got = apart(PathBuf::new(), long, move |_| Err(locked)).await;
    assert_eq!(got, Err(PASSWORD));
}
