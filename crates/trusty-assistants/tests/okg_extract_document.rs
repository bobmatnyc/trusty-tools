//! The built binary as the reader of one document (#14482).
//!
//! Why: `ta okg import-drive` starts its own binary for each PDF and Office
//! file. The unit tests put a shell in its place, so only this test proves
//! that the real one answers as the import expects.
//! Test: this file IS the test.

mod common;

include!("../src/okg_import/drive/tests/pdf.rs");

/// The exit code and both outputs for a file `name` with `bytes`.
fn read(name: &str, bytes: &[u8]) -> (Option<i32>, String, String) {
    let home = tempfile::tempdir().expect("home");
    let path = home.path().join(name);
    std::fs::write(&path, bytes).expect("file");
    let mut cmd = common::ta(&home);
    let out = cmd.arg("extract-document").arg(&path).output();
    let out = out.expect("run ta");
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

#[test]
fn the_binary_reads_one_document() {
    let (code, text, _) = read("plan.pdf", &pdf(Some("Boat plan")));
    assert_eq!(code, Some(0));
    assert!(text.contains("Boat plan"), "{text:?}");
    // The code alone says why there is no text.
    for name in ["plan.pdf", "plan.docx", "plan.xlsx", "plan.pptx"] {
        let got = read(name, b"a line that is no document");
        assert_eq!(got, (Some(41), String::new(), String::new()), "{name}");
    }
}
