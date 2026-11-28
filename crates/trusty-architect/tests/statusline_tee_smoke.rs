//! #12030 P3a: the shipped `trusty-architect-statusline-tee` and the
//! library's fail-open arms, with tm stand-ins written into a tempdir (the
//! test tree only, Architect ruling Q2).

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use trusty_architect::statusline_tee::{CACHE_NAME, Paths, TEMP_PREFIX, run, run_tm};

mod exec_stub;

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-statusline-tee");
const PAYLOAD: &[u8] =
    br#"{"model":{"id":"claude-sample-1"},"rate_limits":{"five_hour":{"used_percentage":5}}}"#;

/// A tm stand-in in `dir` that copies its stdin to `<dir>/seen` and exits `code`.
fn stub_tm(dir: &Path, code: i32) -> PathBuf {
    let tm = dir.join("tm");
    let body = format!(
        "#!/bin/sh\ncat > '{}/seen'\necho RENDER\nexit {code}\n",
        dir.display()
    );
    exec_stub::write_executable(&tm, body).unwrap();
    tm
}

fn paths(dir: &Path, tm: PathBuf) -> Paths {
    let inbox = dir.join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::write(
        dir.join("c.json"),
        r#"{"oauthAccount": {"emailAddress": "a@example.com"}}"#,
    )
    .unwrap();
    Paths {
        inbox,
        claude_json: Some(dir.join("c.json")),
        tm,
    }
}

fn shipped(cwd: &Path, env: &[(&str, &Path)], stdin: &[u8]) -> (Vec<u8>, Vec<u8>, Option<i32>) {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.stdout, out.stderr, out.status.code())
}

/// AC7: one plain run of the shipped binary, the frozen Python test's case.
// Python: test_statusline_tee_caches_and_passes_through
#[test]
fn test_statusline_tee_caches_and_passes_through() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::create_dir(d.join("inbox")).unwrap();
    std::fs::write(
        d.join("c.json"),
        r#"{"oauthAccount": {"emailAddress": "a@b.c"}}"#,
    )
    .unwrap();
    let tm = d.join("tm");
    exec_stub::write_executable(&tm, "#!/bin/sh\necho RENDER:$(cat)\n").unwrap();
    let inbox = d.join("inbox");
    let cj = d.join("c.json");
    let env = |inbox: &Path| -> Vec<(&str, PathBuf)> {
        vec![
            ("SUPERVISOR_INBOX_DIR", inbox.to_path_buf()),
            ("USAGE_CLAUDE_JSON", cj.clone()),
            ("TM_BIN", tm.clone()),
        ]
    };
    let run_env = |inbox: &Path, payload: &[u8]| {
        let e = env(inbox);
        let refs: Vec<(&str, &Path)> = e.iter().map(|(k, v)| (*k, v.as_path())).collect();
        shipped(d, &refs, payload)
    };
    let (out, _, code) = run_env(&inbox, br#"{"x":1}"#);
    assert_eq!(out, b"RENDER:{\"x\":1}\n");
    assert_eq!(code, Some(0));
    assert!(!inbox.join(CACHE_NAME).exists());
    let (out, _, code) = run_env(
        &inbox,
        br#"{"rate_limits":{"five_hour":{"used_percentage":5}}}"#,
    );
    assert_eq!(code, Some(0));
    assert!(String::from_utf8_lossy(&out).contains("RENDER"));
    let cache = std::fs::read_to_string(inbox.join(CACHE_NAME)).unwrap();
    let (first, rest) = cache.split_once('\n').unwrap();
    assert_eq!(first, "a@b.c");
    let v: serde_json::Value = serde_json::from_str(rest).unwrap();
    assert_eq!(v["rate_limits"]["five_hour"]["used_percentage"], 5);
    // A cache failure must not break the render.
    let (out, _, code) = run_env(&d.join("missing"), br#"{"rate_limits":{}}"#);
    assert!(String::from_utf8_lossy(&out).contains("RENDER"));
    assert_eq!(code, Some(0));
}

/// Architect ruling Q2: with `TM_BIN` unset the shipped binary runs
/// `$HOME/.cargo/bin/tm`; a `tm` stub first on `PATH` is never run.
#[test]
fn shipped_default_tm_never_resolves_through_a_path_stub() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let bin = d.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let marker = d.join("stub-ran");
    exec_stub::write_executable(
        &bin.join("tm"),
        format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    )
    .unwrap();
    let path = OsString::from(format!("{}:/usr/bin:/bin", bin.display()));
    let out = Command::new(BIN)
        .current_dir(d)
        .env_clear()
        .env("PATH", &path)
        .env("HOME", d)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(127));
    assert!(!marker.exists(), "the PATH stub ran");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("{}/.cargo/bin/tm", d.display())),
        "{err}"
    );
    std::fs::create_dir_all(d.join(".cargo/bin")).unwrap();
    let real = d.join(".cargo/bin/tm");
    exec_stub::write_executable(&real, "#!/bin/sh\necho home-tm \"$@\"\n").unwrap();
    let out = Command::new(BIN)
        .arg("--x")
        .current_dir(d)
        .env_clear()
        .env("PATH", &path)
        .env("HOME", d)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"home-tm statusline --x\n");
    assert!(!marker.exists());
}

/// Bytes that are not UTF-8 reach tm and the cache unchanged; the replay
/// recordings hold text only, so this case is covered here.
#[test]
fn shipped_passes_non_utf8_stdin_through_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let tm = stub_tm(d, 0);
    let p = paths(d, tm.clone());
    let payload = b"\xff\xfe\"rate_limits\"\x80\n";
    let (out, _, code) = shipped(
        d,
        &[
            ("TM_BIN", &tm),
            ("SUPERVISOR_INBOX_DIR", &p.inbox),
            ("USAGE_CLAUDE_JSON", &d.join("c.json")),
        ],
        payload,
    );
    assert_eq!((out.as_slice(), code), (&b"RENDER\n"[..], Some(0)));
    assert_eq!(
        std::fs::read(d.join("seen")).unwrap(),
        b"\xff\xfe\"rate_limits\"\x80"
    );
    let cache = std::fs::read(p.inbox.join(CACHE_NAME)).unwrap();
    assert_eq!(cache, b"a@example.com\n\xff\xfe\"rate_limits\"\x80\n");
}

#[test]
fn exec_failures_map_to_the_shell_codes() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("plain"), "#!/bin/sh\necho no\n").unwrap();
    exec_stub::write_executable(&d.join("bad-interp"), "#!/no/such/interpreter\n").unwrap();
    let rows: [(PathBuf, i32); 4] = [
        (d.join("missing"), 127),
        (d.join("plain"), 126),
        (d.to_path_buf(), 126),
        (d.join("bad-interp"), 126),
    ];
    for (tm, want) in rows {
        assert_eq!(run_tm(&tm, &[], b""), want, "{}", tm.display());
    }
}

#[test]
fn tm_exit_codes_and_signals_pass_through() {
    let dir = tempfile::tempdir().unwrap();
    for code in [0, 1, 42, 255] {
        let tm = stub_tm(dir.path(), code);
        assert_eq!(run_tm(&tm, &[], PAYLOAD), code);
    }
    let tm = dir.path().join("sig");
    exec_stub::write_executable(&tm, "#!/bin/sh\nkill -TERM $$\n").unwrap();
    assert_eq!(run_tm(&tm, &[], b""), 128 + 15);
    exec_stub::write_executable(&tm, "#!/bin/sh\nkill -KILL $$\n").unwrap();
    assert_eq!(run_tm(&tm, &[], b""), 128 + 9);
}

/// A tm that exits without reading a payload larger than a pipe buffer:
/// the write fails with EPIPE and the code is still tm's.
#[test]
fn tm_not_reading_stdin_keeps_its_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let tm = dir.path().join("tm");
    exec_stub::write_executable(&tm, "#!/bin/sh\nexit 3\n").unwrap();
    let big = vec![b'x'; 1 << 20];
    assert_eq!(run_tm(&tm, &[], &big), 3);
}

/// Asserts tm ran with the payload and its code came back.
fn assert_tm_ran(d: &Path, code: i32) {
    assert_eq!(code, 7);
    assert_eq!(std::fs::read(d.join("seen")).unwrap(), PAYLOAD);
}

fn run_with(p: &Paths, pid: u32) -> i32 {
    run(&[], p, &mut &PAYLOAD[..], pid)
}

/// AC4: no inbox directory.
#[test]
fn a_missing_inbox_fails_open_and_tm_still_runs() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let mut p = paths(d, stub_tm(d, 7));
    p.inbox = d.join("no-inbox");
    assert_tm_ran(d, run_with(&p, 11));
    assert!(!p.inbox.exists());
}

/// AC4: the temp path is taken by a directory, so the create fails.
#[test]
fn a_temp_path_that_is_a_directory_fails_open() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let p = paths(d, stub_tm(d, 7));
    std::fs::create_dir(p.inbox.join(format!("{TEMP_PREFIX}12"))).unwrap();
    assert_tm_ran(d, run_with(&p, 12));
    assert!(!p.inbox.join(CACHE_NAME).exists());
}

/// AC4: the cache path is a directory, so the rename fails; the port
/// removes the temp file (the script's `mv` would move it into the directory).
#[test]
fn a_cache_path_that_is_a_directory_fails_open_and_leaves_no_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let p = paths(d, stub_tm(d, 7));
    std::fs::create_dir(p.inbox.join(CACHE_NAME)).unwrap();
    assert_tm_ran(d, run_with(&p, 13));
    assert!(!p.inbox.join(format!("{TEMP_PREFIX}13")).exists());
    assert_eq!(
        std::fs::read_dir(p.inbox.join(CACHE_NAME)).unwrap().count(),
        0
    );
}

/// AC4: an unreadable claude.json gives an empty account line; the cache
/// is still written and tm still runs.
#[test]
fn an_unreadable_claude_json_still_writes_the_cache_with_an_empty_account() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let mut p = paths(d, stub_tm(d, 7));
    p.claude_json = Some(d.to_path_buf());
    assert_tm_ran(d, run_with(&p, 14));
    let mut want = b"\n".to_vec();
    want.extend_from_slice(PAYLOAD);
    want.push(b'\n');
    assert_eq!(std::fs::read(p.inbox.join(CACHE_NAME)).unwrap(), want);
}

/// Architect ruling (#12030 P3a) condition 2: a claude-config default that
/// does not resolve (a broken `install.toml`) gives an empty account line;
/// the cache is still written and tm runs with its exit code returned.
#[test]
fn an_unresolvable_claude_config_fails_open_with_an_empty_account() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let tm = stub_tm(d, 7);
    let inbox = d.join("inbox");
    let install = trusty_architect::install_paths::install_file_path(d);
    std::fs::create_dir_all(install.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::write(install, "[broken\n").unwrap();
    let env = |k: &str| match k {
        "HOME" => Some(d.as_os_str().to_owned()),
        "SUPERVISOR_INBOX_DIR" => Some(inbox.as_os_str().to_owned()),
        "TM_BIN" => Some(tm.as_os_str().to_owned()),
        _ => None,
    };
    let p = Paths::resolve(&env, d);
    assert_eq!(p.claude_json, None);
    assert_tm_ran(d, run_with(&p, 15));
    let mut want = b"\n".to_vec();
    want.extend_from_slice(PAYLOAD);
    want.push(b'\n');
    assert_eq!(std::fs::read(inbox.join(CACHE_NAME)).unwrap(), want);
}
