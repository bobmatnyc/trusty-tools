//! `build_inputs` unit tests (#12717 PR3a-2); the parity cases are in
//! tests/dashboard_live_views_pr3a2.rs.

use std::path::{Path, PathBuf};

use super::{BuildInputError, action_lines, head_branch, job_path, tail_lines, worktree_branch};
use crate::build::refresh::CmdOut;

#[test]
fn tail_lines_reads_only_the_last_bytes() {
    let t = tempfile::tempdir().expect("tempdir");
    let p = t.path().join("log");
    std::fs::write(&p, "first\nsecond\r\nthird\n").expect("write");
    assert_eq!(
        tail_lines(&p, 1 << 20).expect("tail"),
        ["first", "second", "third"]
    );
    // Only the last 9 bytes are read: a cut first line, as the script reads it.
    assert_eq!(tail_lines(&p, 9).expect("tail"), ["d", "third"]);
}

#[test]
fn tail_lines_missing_file_is_empty() {
    let t = tempfile::tempdir().expect("tempdir");
    assert!(
        tail_lines(&t.path().join("none"), 10)
            .expect("empty")
            .is_empty()
    );
    let file = t.path().join("file");
    std::fs::write(&file, "x").expect("write");
    let through = file.join("log");
    assert!(tail_lines(&through, 10).expect("empty").is_empty());
}

#[test]
fn tail_lines_unreadable_file_is_an_error() {
    // #12717 fail closed: the script read this as no lines.
    let t = tempfile::tempdir().expect("tempdir");
    let got = tail_lines(t.path(), 10);
    assert!(matches!(got, Err(BuildInputError::Read { .. })), "{got:?}");
}

fn write(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(p, text).expect("write");
}

#[test]
fn head_branch_reads_plain_and_linked_layouts() {
    let t = tempfile::tempdir().expect("tempdir");
    let r = t.path();
    write(&r.join("plain/.git/HEAD"), "ref: refs/heads/feat/x\n");
    write(
        &r.join("linked/.git"),
        &format!("gitdir: {}\n", r.join("gd").display()),
    );
    write(&r.join("gd/HEAD"), "ref: refs/heads/fix_1\n");
    write(&r.join("rel/.git"), "gitdir: ../gd\n");
    write(
        &r.join("detached/.git/HEAD"),
        &format!("{}\n", "a".repeat(40)),
    );
    write(&r.join("odd/.git"), "not a gitdir line\n");
    write(&r.join("short/.git/HEAD"), "abc\n");
    std::fs::create_dir_all(r.join("bare")).expect("mkdir");
    let cases: [(&str, (bool, Option<&str>)); 8] = [
        ("plain", (true, Some("feat/x"))),
        ("linked", (true, Some("fix_1"))),
        ("rel", (true, Some("fix_1"))),
        ("detached", (true, None)),
        ("odd", (false, None)),
        ("short", (false, None)),
        ("bare", (false, None)),
        ("gone", (true, None)),
    ];
    for (name, (known, b)) in cases {
        let got = head_branch(&r.join(name));
        assert_eq!(got, (known, b.map(str::to_owned)), "{name}");
    }
}

#[test]
fn worktree_branch_asks_git_only_for_an_odd_layout() {
    let t = tempfile::tempdir().expect("tempdir");
    write(&t.path().join("plain/.git/HEAD"), "ref: refs/heads/main\n");
    write(&t.path().join("odd/.git"), "junk\n");
    let calls = std::cell::RefCell::new(Vec::new());
    let run = |argv: &[String]| -> Result<CmdOut, String> {
        calls.borrow_mut().push(argv.join(" "));
        Ok(CmdOut {
            code: 0,
            stdout: "from-git\n".into(),
            stderr: String::new(),
        })
    };
    let plain = t.path().join("plain").to_string_lossy().into_owned();
    let odd = t.path().join("odd").to_string_lossy().into_owned();
    assert_eq!(worktree_branch(&plain, &run), Some("main".into()));
    assert!(calls.borrow().is_empty(), "a plain layout spawns nothing");
    assert_eq!(worktree_branch(&odd, &run), Some("from-git".into()));
    assert_eq!(
        calls.borrow()[0],
        format!("git -C {odd} rev-parse --abbrev-ref HEAD")
    );
    let fail = |_: &[String]| -> Result<CmdOut, String> { Err("TimeoutExpired".into()) };
    assert_eq!(
        worktree_branch(&odd, &fail),
        None,
        "a failed git is an unknown branch"
    );
    let detached = |_: &[String]| -> Result<CmdOut, String> {
        Ok(CmdOut {
            code: 0,
            stdout: "HEAD\n".into(),
            stderr: String::new(),
        })
    };
    assert_eq!(worktree_branch(&odd, &detached), None);
}

#[test]
fn job_path_reads_the_path_before_args() {
    assert_eq!(
        job_path("start=x path=/w/a args=path=/w/b"),
        Some("/w/a".into())
    );
    assert_eq!(job_path("start=x path= args=y"), None);
    assert_eq!(job_path("junk"), None);
}

#[test]
fn action_lines_format_the_window() {
    // `"- %s %s: %s" % (r["ts"], r.get("who", ""), r.get("what", ""))` over
    // the act records of the last 7 days.
    let t = tempfile::tempdir().expect("tempdir");
    let log = t.path().join(".trusty-mpm/datg/log.jsonl");
    let rec = |ts: &str, rest: &str| {
        format!("{{\"t\": \"{ts}\", \"kind\": \"act\", \"ts\": \"{ts}\"{rest}}}\n")
    };
    let text = [
        rec(
            "2026-11-20T10:40Z",
            ", \"who\": \"arch\", \"what\": \"released v1\"",
        ),
        rec("2026-11-20T10:41Z", ", \"what\": \"no who\""),
        rec(
            "2026-11-01T10:40Z",
            ", \"who\": \"arch\", \"what\": \"too old\"",
        ),
    ]
    .concat();
    write(&log, &text);
    let w = crate::il::Where {
        project: PathBuf::from(t.path()),
        ..Default::default()
    };
    let got = action_lines(&w, 1_795_176_000.0).expect("acts");
    assert_eq!(
        got,
        [
            "- 2026-11-20T10:40Z arch: released v1",
            "- 2026-11-20T10:41Z : no who"
        ]
    );
}

#[test]
fn action_lines_skip_an_act_without_ts() {
    // #12717 ruling: a record without `ts` is skipped; the others still render.
    let t = tempfile::tempdir().expect("tempdir");
    let log = t.path().join(".trusty-mpm/datg/log.jsonl");
    let text = concat!(
        "{\"t\": \"2026-11-20T10:40Z\", \"kind\": \"act\", \"ts\": \"2026-11-20T10:40Z\", ",
        "\"who\": \"arch\", \"what\": \"before\"}\n",
        "{\"t\": \"2026-11-20T10:41Z\", \"kind\": \"act\", \"who\": \"arch\", \"what\": \"no ts\"}\n",
        "{\"t\": \"2026-11-20T10:42Z\", \"kind\": \"act\", \"ts\": \"2026-11-20T10:42Z\", ",
        "\"who\": \"arch\", \"what\": \"after\"}\n",
    );
    write(&log, text);
    let w = crate::il::Where {
        project: PathBuf::from(t.path()),
        ..Default::default()
    };
    let got = action_lines(&w, 1_795_176_000.0).expect("acts");
    assert_eq!(
        got,
        [
            "- 2026-11-20T10:40Z arch: before",
            "- 2026-11-20T10:42Z arch: after"
        ]
    );
}
