//! Shared helpers for the three interface tests.
//!
//! The converter worker is a separate build (`workers/summarizer-convert`,
//! Rust 1.98) that this workspace does not compile. Tests that need it read
//! its path from `TRUSTY_SUMMARIZER_CONVERT`; without it they print why they
//! did not run. Every other test names a worker explicitly (a missing one),
//! so no worker found on `PATH` changes a result.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// The worker named by `TRUSTY_SUMMARIZER_CONVERT`, when it exists.
pub fn worker() -> Option<PathBuf> {
    let w = std::env::var_os("TRUSTY_SUMMARIZER_CONVERT").map(PathBuf::from);
    if w.as_deref().is_none_or(|p| !p.is_file()) {
        eprintln!("worker test not run: set TRUSTY_SUMMARIZER_CONVERT to a built worker");
        return None;
    }
    w
}

/// A worker path that does not exist.
pub fn no_worker(dir: &Path) -> PathBuf {
    dir.join("no-such-worker")
}

/// The worker package's survey fixtures (same text in every format).
pub fn survey(ext: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../workers/summarizer-convert/tests/fixtures")
        .join(format!("survey.{ext}"))
}

/// The survey's known sentence fragments.
pub const SURVEY_TEXT: &[&str] = &["forty two lights", "three were dark"];

/// `名前,年齢\r\n佐藤,30\r\n髙橋,35\r\n` in Shift_JIS (CP932); 髙 is 0xEEE0.
pub const SJIS_CSV: &[u8] =
    b"\x96\xbc\x91\x4f,\x94\x4e\x97\xee\r\n\x8d\xb2\x93\xa1,30\r\n\xee\xe0\x8b\xb4,35\r\n";

/// The Markdown table [`SJIS_CSV`] renders as.
pub const SJIS_TABLE: &str = "| 名前 | 年齢 |\n| --- | --- |\n| 佐藤 | 30 |\n| 髙橋 | 35 |\n";

/// Writes `bytes` to `dir/name`.
pub fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}
