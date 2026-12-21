//! Shared helpers for the three interface tests.
//!
//! The converter worker is a separate workspace (`workers/summarizer-convert`,
//! pinned to 1.98.1, MSRV 1.94, published) that this workspace does not
//! compile. The tests that need it
//! are compiled only with `--features worker-tests` and then require
//! `TRUSTY_SUMMARIZER_CONVERT` to name a built worker: they fail without
//! one, so none of them ever passes without running (#13950 review). Every
//! other test names a worker explicitly (a missing one), so no worker found
//! on `PATH` changes a result.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The worker `TRUSTY_SUMMARIZER_CONVERT` names. Panics when it is unset
/// or names no file: a worker test never passes without the worker.
pub fn worker() -> PathBuf {
    let Some(w) = std::env::var_os("TRUSTY_SUMMARIZER_CONVERT").map(PathBuf::from) else {
        panic!("--features worker-tests needs TRUSTY_SUMMARIZER_CONVERT set to a built worker");
    };
    assert!(
        w.is_file(),
        "TRUSTY_SUMMARIZER_CONVERT names no file: {}",
        w.display()
    );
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

/// The worker install command a missing-worker message must name (#13967).
pub const INSTALL: &str = "cargo install --locked trusty-summarizer-convert";

/// Why (#13967): "only trusty-markdown installed" means no `--worker`, no
/// `TRUSTY_SUMMARIZER_CONVERT` and no worker beside the binary or on `PATH`.
/// What: a `trusty-markdown` command with that environment: the variable
/// removed and `PATH` an empty directory then the binary's own directory (as
/// after a `cargo install`). Panics when a worker sits beside the test
/// binary, so the test never passes on a worker found there.
pub fn without_any_worker(dir: &Path) -> Command {
    let bin = Path::new(env!("CARGO_BIN_EXE_trusty-markdown"));
    let beside = bin
        .with_file_name(trusty_summarizer::worker::proto::WORKER_BIN)
        .with_extension(std::env::consts::EXE_EXTENSION);
    assert!(
        !beside.exists(),
        "a worker beside the test binary would be found: {}",
        beside.display()
    );
    let empty = dir.join("empty-path");
    std::fs::create_dir_all(&empty).unwrap();
    let mut cmd = Command::new(bin);
    let path = std::env::join_paths([empty.as_path(), bin.parent().unwrap()]).unwrap();
    cmd.env_remove(trusty_summarizer::worker::WORKER_ENV)
        .env("PATH", path);
    cmd
}
