//! #12283: the citation rules against the vectors `gen_goldens.py` took from `instructions_verify.py`.

use serde_json::Value;

use super::cite::{normalize, parse_ts, quote_in_turn, quote_sha256, ts_equal};

fn vectors() -> Value {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/instructions/goldens.json");
    let g: Value =
        serde_json::from_str(&std::fs::read_to_string(p).expect("goldens")).expect("json");
    g["vectors"].clone()
}

fn rows<'a>(v: &'a Value, k: &str) -> &'a Vec<Value> {
    v[k].as_array().expect("vector list")
}

fn st(v: &Value) -> &str {
    v.as_str().expect("string")
}

#[test]
fn instructions_vectors_match_python() {
    let v = vectors();
    for r in rows(&v, "normalize") {
        assert_eq!(normalize(st(&r[0])), st(&r[1]), "normalize {r}");
    }
    for r in rows(&v, "quote_in_turn") {
        let got = match quote_in_turn(st(&r[0]), st(&r[1])) {
            Ok(()) => (true, String::new()),
            Err(why) => (false, why),
        };
        assert_eq!(
            got,
            (r[2][0].as_bool().expect("ok"), st(&r[2][1]).to_owned()),
            "quote_in_turn {r}"
        );
    }
    for r in rows(&v, "parse_ts") {
        let want = r[1]
            .as_array()
            .map(|p| (p[0].as_i64().expect("ms"), p[1].as_bool().expect("frac")));
        assert_eq!(parse_ts(st(&r[0])), want, "parse_ts {r}");
    }
    for r in rows(&v, "ts_equal") {
        assert_eq!(
            ts_equal(st(&r[0]), st(&r[1])),
            r[2].as_bool().expect("bool"),
            "ts_equal {r}"
        );
    }
    for r in rows(&v, "sha256") {
        assert_eq!(quote_sha256(st(&r[0])), st(&r[1]), "sha256 {r}");
    }
}

/// #12283: a torn last line is ended before the new row; a clean or new file
/// gets the row alone (the prototype's bytes).
#[test]
fn instructions_append_repairs_a_torn_tail() {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (seed, want) in [
        (Some("a\nhalf"), "a\nhalf\nrow\n"),
        (Some("a\n"), "a\nrow\n"),
        (Some(""), "row\n"),
        (None, "row\n"),
    ] {
        let p = tmp.path().join("sub/registry.jsonl");
        let _ = std::fs::remove_file(&p);
        if let Some(seed) = seed {
            std::fs::create_dir_all(tmp.path().join("sub")).expect("dir");
            std::fs::write(&p, seed).expect("seed");
        }
        let path = p.to_string_lossy().into_owned();
        super::append(&path, "row", true).expect("append");
        assert_eq!(
            std::fs::read_to_string(&p).expect("read"),
            want,
            "seed {seed:?}"
        );
    }
}

fn injected(f: &mut std::fs::File) -> std::io::Result<()> {
    use std::io::Write;
    f.write_all(b"# 0001. Half a dra")?;
    Err(std::io::Error::other("injected write failure"))
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .expect("read_dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// #12283: a draft whose write fails after the exclusive create is removed.
#[test]
fn instructions_adr_partial_write_is_removed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = tmp.path().join("0001-draft.md");
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
        .expect("create");
    let r = super::adr::fill_or_remove(f, &p, injected);
    assert!(r.is_err(), "the write error returns");
    assert_eq!(names(tmp.path()), Vec::<String>::new(), "no partial draft");
}

/// #12283: a failed layout write publishes nothing; a good one publishes the
/// whole file and never clobbers one already there.
#[test]
fn instructions_adr_layout_never_publishes_a_partial_file() {
    use std::io::Write;
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = tmp.path().join("INDEX.md");
    assert!(super::adr::publish_new(&p, injected).is_err());
    assert_eq!(names(tmp.path()), Vec::<String>::new(), "no partial file");
    super::adr::publish_new(&p, |f| f.write_all(b"whole\n")).expect("publish");
    super::adr::publish_new(&p, |f| f.write_all(b"other\n")).expect("kept");
    assert_eq!(std::fs::read_to_string(&p).expect("read"), "whole\n");
    assert_eq!(names(tmp.path()), ["INDEX.md"], "no temp file left");
}

/// #12283: a full disk fails the append instead of passing silently.
#[cfg(target_os = "linux")]
#[test]
fn instructions_append_fails_on_a_full_disk() {
    assert!(super::append("/dev/full", "row", true).is_err());
}
