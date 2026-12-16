//! The release layout (#12470): `trusty-summarizer` and
//! `trusty-summarizer-convert` copied side by side into one directory, as the
//! release archive carries them and the installer places them, with no
//! config entry, no `$TRUSTY_SUMMARIZER_CONVERT` and the directory off
//! `PATH`. No network, no model.
//!
//! Like `sizes.rs`, it needs `cargo build -p trusty-summarizer` in this
//! workspace first, so the CLI sits beside the worker binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const REAL: &str = env!("CARGO_BIN_EXE_trusty-summarizer-convert");

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Copies both binaries into `dir`, the archive's flat layout.
fn install(dir: &Path) -> PathBuf {
    let exe = |n: &str| format!("{n}{}", std::env::consts::EXE_SUFFIX);
    let cli = Path::new(REAL).with_file_name(exe("trusty-summarizer"));
    assert!(
        cli.is_file(),
        "trusty-summarizer not built at {}: run `cargo build -p trusty-summarizer` in workers/summarizer-convert",
        cli.display()
    );
    std::fs::create_dir_all(dir).unwrap();
    std::fs::copy(&cli, dir.join(exe("trusty-summarizer"))).unwrap();
    std::fs::copy(REAL, dir.join(exe("trusty-summarizer-convert"))).unwrap();
    dir.join(exe("trusty-summarizer"))
}

fn json_lines(out: &Output) -> Vec<Value> {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Why (#12470): a release install answered `worker_missing` for PDF and
/// Office files because the archive held no worker; the archive must carry
/// both binaries and they must work with no further step.
/// What: in the flat layout, `worker` finds the worker beside the CLI and
/// its hello matches; `size` converts a PDF and a DOCX; a short PDF reads
/// in full with `read --lines 1-N` (D5x).
/// Test: This is the test.
#[test]
fn release_layout_converts_pdf_and_docx_with_no_setup() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    let cli = install(&bin_dir);
    let config = tmp.path().join("config.toml");
    std::fs::write(
        &config,
        format!("[cache]\ndir = {:?}\n", tmp.path().join("cache")),
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(&cli)
            .current_dir(tmp.path())
            .env_remove("TRUSTY_SUMMARIZER_CONVERT")
            .env_remove("TRUSTY_SUMMARIZER_CONFIG")
            .env_remove("TRUSTY_SUMMARIZER_CACHE_DIR")
            .env("PATH", "/usr/bin:/bin")
            .env("TRUSTY_SUMMARIZER_RUNTIME_DIR", tmp.path().join("run"))
            .env(
                "TRUSTY_SUMMARIZER_USAGE_LOG",
                tmp.path().join("usage.jsonl"),
            )
            .env(
                "TRUSTY_SUMMARIZER_MISS_LOG",
                tmp.path().join("misses.jsonl"),
            )
            .arg("--config")
            .arg(&config)
            .args(args)
            .output()
            .unwrap()
    };

    let check = json_lines(&run(&["worker"]));
    assert_eq!(check.len(), 1, "{check:?}");
    assert_eq!(check[0]["status"], "ok", "{check:?}");
    assert_eq!(
        Path::new(check[0]["worker"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        bin_dir
            .join(format!(
                "trusty-summarizer-convert{}",
                std::env::consts::EXE_SUFFIX
            ))
            .canonicalize()
            .unwrap()
    );
    for format in ["pdf", "docx"] {
        assert!(
            check[0]["formats"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f == format),
            "{check:?}"
        );
    }

    let pdf = fixture("survey.pdf");
    let docx = fixture("survey.docx");
    let sizes = json_lines(&run(&[
        "size",
        pdf.to_str().unwrap(),
        docx.to_str().unwrap(),
    ]));
    assert_eq!(sizes.len(), 2, "{sizes:?}");
    for (size, format) in sizes.iter().zip(["pdf", "docx"]) {
        assert_eq!(size["format"], format, "{size}");
        assert!(size["error"].is_null(), "{size}");
        assert!(size["tokens_est"].as_u64().unwrap() > 0, "{size}");
    }

    // #13630: single 8,000 limit (D7s): a PDF under 8,000 tokens is read whole.
    assert!(sizes[0]["tokens_est"].as_u64().unwrap() < 8000);
    let lines = sizes[0]["lines"].as_u64().unwrap();
    let out = run(&[
        "read",
        "--lines",
        &format!("1-{lines}"),
        pdf.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count() as u64, lines, "{text}");
}
