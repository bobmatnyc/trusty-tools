//! The `hooks/route-documents` Claude Code `PreToolUse` hook, driven with
//! sample hook JSON on stdin for each row of its decision table.
//!
//! The child's `PATH` holds only a link to the built binary (or nothing),
//! so the result never depends on what the developer has installed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use trusty_summarizer::worker::proto::Hello;

/// `hooks/route-documents` in this crate's directory.
fn script() -> PathBuf {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("hooks/route-documents");
    assert!(
        p.is_file(),
        "hooks/route-documents not found at {}",
        p.display()
    );
    p
}

fn python3() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("python3"))
        .find(|p| p.is_file())
        .expect("python3 on PATH")
}

struct Fixture {
    tmp: tempfile::TempDir,
    /// A stand-in converter worker that answers the current hello (#12470).
    worker: PathBuf,
}

/// The limit the fixture config sets (#13630): not the default, so a hook
/// that carried its own number would fail.
const LIMIT: usize = 100;

/// A shell script that prints `hello` as its hello line, then waits for
/// stdin to close: enough for the CLI's `worker` check.
fn stand_in_worker(dir: &Path, name: &str, hello: &Hello) -> PathBuf {
    let line = serde_json::to_string(hello).unwrap();
    shell_script(
        dir,
        name,
        &format!("printf '%s\\n' '{line}'\ncat >/dev/null\n"),
    )
}

impl Fixture {
    fn new() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let with = tmp.path().join("bin-with");
        std::fs::create_dir(&with).unwrap();
        std::os::unix::fs::symlink(
            env!("CARGO_BIN_EXE_trusty-summarizer"),
            with.join("trusty-summarizer"),
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join("bin-without")).unwrap();
        let docs = tmp.path().join("docs");
        std::fs::create_dir(&docs).unwrap();
        for name in [
            "a.pdf", "b.DOCX", "c.pptx", "d.html", "e.htm", "f.eml", "g.xlsx",
        ] {
            std::fs::write(docs.join(name), "x").unwrap();
        }
        // #13630: one word is one token (`tokens_est`); at the limit is
        // read whole, one over is routed.
        std::fs::write(docs.join("under.md"), "w ".repeat(LIMIT)).unwrap();
        std::fs::write(docs.join("at.md"), "é ".repeat(LIMIT + 1)).unwrap();
        std::fs::write(docs.join("at.txt"), "z ".repeat(LIMIT + 1)).unwrap();
        std::fs::write(docs.join("big.rs"), "// x\n".repeat(40_000)).unwrap();
        // The CLI the hook asks reads this config, never the developer's.
        std::fs::write(
            tmp.path().join("config.toml"),
            format!("[read]\nfull_max_tokens = {LIMIT}\n"),
        )
        .unwrap();
        let worker = stand_in_worker(tmp.path(), "worker-ok", &Hello::current());
        Fixture { tmp, worker }
    }

    fn doc(&self, name: &str) -> String {
        self.tmp
            .path()
            .join("docs")
            .join(name)
            .display()
            .to_string()
    }

    fn run(&self, input: &Value, cli_on_path: bool) -> Output {
        self.run_with_worker(input, cli_on_path, &self.worker)
    }

    /// `run`, with `$TRUSTY_SUMMARIZER_CONVERT` naming `worker`.
    fn run_with_worker(&self, input: &Value, cli_on_path: bool, worker: &Path) -> Output {
        let bin = if cli_on_path {
            "bin-with"
        } else {
            "bin-without"
        };
        self.run_on_path(input, &self.tmp.path().join(bin), worker)
    }

    /// The hook with `PATH` set to `path` alone.
    fn run_on_path(&self, input: &Value, path: &Path, worker: &Path) -> Output {
        let mut child = Command::new(python3())
            .arg("-I")
            .arg(script())
            .env("PATH", path)
            .env("TRUSTY_SUMMARIZER_CONVERT", worker)
            .env(
                "TRUSTY_SUMMARIZER_CONFIG",
                self.tmp.path().join("config.toml"),
            )
            .env(
                "TRUSTY_SUMMARIZER_USAGE_LOG",
                self.tmp.path().join("usage.jsonl"),
            )
            // #13630: `size` converts and caches; never in the developer's cache.
            .env("TRUSTY_SUMMARIZER_CACHE_DIR", self.tmp.path().join("cache"))
            .current_dir(self.tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

/// Hook input as Claude Code sends it for a Read.
fn read_input(file_path: &str) -> Value {
    json!({
        "session_id": "s1",
        "transcript_path": "/tmp/t.jsonl",
        "cwd": "/",
        "hook_event_name": "PreToolUse",
        "tool_name": "Read",
        "tool_input": {"file_path": file_path},
    })
}

/// `None` for allow (exit 0, empty stdout), else the deny reason.
fn decision(out: &Output) -> Option<String> {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    if out.stdout.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let h = &v["hookSpecificOutput"];
    assert_eq!(h["hookEventName"], "PreToolUse");
    assert_eq!(h["permissionDecision"], "deny");
    Some(h["permissionDecisionReason"].as_str().unwrap().to_string())
}

#[test]
fn documents_are_routed_and_everything_else_is_read() {
    let f = Fixture::new();
    for name in [
        "a.pdf", "b.DOCX", "c.pptx", "d.html", "e.htm", "f.eml", "at.md", "at.txt",
    ] {
        let why = decision(&f.run(&read_input(&f.doc(name)), true))
            .unwrap_or_else(|| panic!("{name} was allowed"));
        for cmd in ["open", "size", "find", "read"] {
            assert!(
                why.contains(&format!("trusty-summarizer {cmd} {}", f.doc(name))),
                "{name}: {why}"
            );
        }
    }
    for name in ["g.xlsx", "under.md", "big.rs", "absent.pdf"] {
        assert_eq!(
            decision(&f.run(&read_input(&f.doc(name)), true)),
            None,
            "{name}"
        );
    }
    // A relative path resolves against the input's `cwd`.
    let mut rel = read_input("docs/a.pdf");
    rel["cwd"] = f.tmp.path().display().to_string().into();
    assert!(decision(&f.run(&rel, true)).is_some());
}

#[test]
fn hook_fails_open() {
    let f = Fixture::new();
    // No CLI on PATH: allowed, with a note on stderr.
    let out = f.run(&read_input(&f.doc("a.pdf")), false);
    assert_eq!(decision(&out), None);
    assert!(String::from_utf8_lossy(&out.stderr).contains("not on PATH"));
    // Another tool, bad JSON, missing fields: allowed.
    let mut other = read_input(&f.doc("a.pdf"));
    other["tool_name"] = "Write".into();
    assert_eq!(decision(&f.run(&other, true)), None);
    assert_eq!(decision(&f.run(&json!({"tool_name": "Read"}), true)), None);
    assert_eq!(decision(&f.run(&json!("not an object"), true)), None);
    let mut child = Command::new(python3())
        .arg("-I")
        .arg(script())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"{not json").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(decision(&out), None);
    assert!(String::from_utf8_lossy(&out.stderr).contains("allowing Read"));
}

#[test]
fn huge_text_is_denied_without_reading_it() {
    let f = Fixture::new();
    // A sparse 32 GiB file: no data on disk, so a whole-file read stalls or
    // exhausts memory. The child gets a deadline and is killed after it.
    let huge = f.tmp.path().join("docs/huge.md");
    std::fs::File::create(&huge)
        .unwrap()
        .set_len(32 << 30)
        .unwrap();
    let mut child = Command::new(python3())
        .arg("-I")
        .arg(script())
        .env("PATH", f.tmp.path().join("bin-with"))
        .env("TRUSTY_SUMMARIZER_CONFIG", f.tmp.path().join("config.toml"))
        .env(
            "TRUSTY_SUMMARIZER_USAGE_LOG",
            f.tmp.path().join("usage.jsonl"),
        )
        .env("TRUSTY_SUMMARIZER_CACHE_DIR", f.tmp.path().join("cache"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = read_input(&huge.display().to_string()).to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let start = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed().as_secs() >= 3 {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("hook still running after 3 s: it is reading the file");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(decision(&child.wait_with_output().unwrap()).is_some());
}

#[test]
fn symlink_is_judged_by_its_target() {
    let f = Fixture::new();
    let docs = f.tmp.path().join("docs");
    for (link, target) in [("l.rs", "a.pdf"), ("l.txt", "at.md"), ("l2.rs", "at.txt")] {
        std::os::unix::fs::symlink(docs.join(target), docs.join(link)).unwrap();
        assert!(
            decision(&f.run(&read_input(&f.doc(link)), true)).is_some(),
            "{link} -> {target} was allowed"
        );
    }
    std::os::unix::fs::symlink(docs.join("g.xlsx"), docs.join("ok.md")).unwrap();
    assert_eq!(decision(&f.run(&read_input(&f.doc("ok.md")), true)), None);
}

/// A Read with `offset`/`limit`/`pages` of a routed document is denied too,
/// and the reason gives the exact `read --lines` command for the requested
/// range (pilot finding).
#[test]
fn partial_reads_are_denied_with_the_exact_range() {
    let f = Fixture::new();
    let md = f.doc("at.md");
    for (extra, range) in [
        (json!({"offset": 24, "limit": 210}), Some("24-233")),
        (json!({"limit": 50}), Some("1-50")),
        (json!({"offset": 100}), None),
    ] {
        let mut input = read_input(&md);
        for (k, v) in extra.as_object().unwrap() {
            input["tool_input"][k] = v.clone();
        }
        let why = decision(&f.run(&input, true)).unwrap_or_else(|| panic!("{extra} allowed"));
        if let Some(r) = range {
            assert!(
                why.contains(&format!("trusty-summarizer read {md} --lines {r}")),
                "{extra}: {why}"
            );
        }
    }
    let mut pdf = read_input(&f.doc("a.pdf"));
    pdf["tool_input"]["pages"] = "1-3".into();
    let why = decision(&f.run(&pdf, true)).expect("pdf with pages allowed");
    assert!(why.contains("trusty-summarizer open"), "{why}");
}

/// A stand-in worker that converts by echoing the document's bytes back as
/// its text (fixture documents are plain ASCII words). Absolute utility
/// paths: the hook's PATH holds only the CLI.
fn echo_worker(dir: &Path) -> PathBuf {
    let hello = serde_json::to_string(&Hello::current()).unwrap();
    shell_script(
        dir,
        "worker-echo",
        &format!(
            "printf '%s\\n' '{hello}'\n\
             while read -r line; do\n\
             id=${{line#*\\\"id\\\":}}; id=${{id%%,*}}\n\
             len=${{line#*\\\"len\\\":}}; len=${{len%%\\}}*}}\n\
             body=$(/usr/bin/head -c \"$len\")\n\
             printf '{{\"status\":\"ok\",\"id\":%s,\"text\":\"%s\"}}\\n' \"$id\" \"$body\"\n\
             done\n"
        ),
    )
}

/// Why (#13630): every PDF and Office Read was denied, however short; the
/// one limit now governs converted documents too.
/// What: with a worker that converts, a converted document at or under the
/// limit is read with Read; one over it is routed to `open`, and the reason
/// names the limit the CLI reported.
/// Test: This is the test.
#[test]
fn converted_documents_are_denied_only_when_large() {
    let f = Fixture::new();
    let worker = echo_worker(f.tmp.path());
    let docs = f.tmp.path().join("docs");
    std::fs::write(docs.join("small.pdf"), "w ".repeat(LIMIT)).unwrap();
    std::fs::write(docs.join("large.docx"), "w ".repeat(LIMIT + 1)).unwrap();
    let small = f.run_with_worker(&read_input(&f.doc("small.pdf")), true, &worker);
    assert_eq!(
        decision(&small),
        None,
        "{}",
        String::from_utf8_lossy(&small.stderr)
    );
    let large = f.run_with_worker(&read_input(&f.doc("large.docx")), true, &worker);
    let why = decision(&large).expect("a large DOCX was allowed");
    assert!(why.contains(&format!("{LIMIT}-token limit")), "{why}");
    assert!(
        why.contains(&format!("trusty-summarizer open {}", f.doc("large.docx"))),
        "{why}"
    );
}

/// Why (#12470): a release install without the converter worker answers
/// `worker_missing` for every PDF; a hook that still denied Read left the
/// agent no way to the documented fallback (read the file directly).
/// What: with the worker absent, or of another build, a converted document's
/// Read is allowed with a note naming the failure; a long text file, which
/// needs no worker, is still routed.
/// Test: This is the test.
#[test]
fn converted_read_is_allowed_when_the_worker_cannot_serve() {
    let f = Fixture::new();
    let other = stand_in_worker(
        f.tmp.path(),
        "worker-other",
        &Hello {
            converter: "xberg-9.9.9+w1".into(),
            ..Hello::current()
        },
    );
    for (worker, kind) in [
        (
            Path::new("/nonexistent/trusty-summarizer-convert"),
            "worker_missing",
        ),
        (other.as_path(), "worker_protocol"),
    ] {
        for name in ["a.pdf", "b.DOCX", "c.pptx"] {
            let out = f.run_with_worker(&read_input(&f.doc(name)), true, worker);
            assert_eq!(decision(&out), None, "{name} denied with {kind}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains(kind), "{name}: {stderr}");
        }
        let at = f.run_with_worker(&read_input(&f.doc("at.md")), true, worker);
        assert!(decision(&at).is_some(), "at.md allowed with {kind}");
    }
}

/// Writes an executable `#!/bin/sh` script `body` at `dir/name`.
fn shell_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Why (#12470, code-critic HIGH): a CLI older than the `worker` subcommand
/// exits 2 with nothing on stdout; allowing on that bypasses a healthy
/// worker and the routing ruling.
/// What: such a CLI on PATH keeps the PDF and Office deny.
/// Test: This is the test.
#[test]
fn converted_read_is_denied_when_the_cli_has_no_worker_subcommand() {
    let f = Fixture::new();
    let old = f.tmp.path().join("bin-old");
    std::fs::create_dir(&old).unwrap();
    shell_script(
        &old,
        "trusty-summarizer",
        "echo \"error: unrecognized subcommand '$1'\" >&2\nexit 2\n",
    );
    for name in ["a.pdf", "b.DOCX", "c.pptx"] {
        let out = f.run_on_path(&read_input(&f.doc(name)), &old, &f.worker);
        assert!(
            decision(&out).is_some(),
            "{name} allowed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Why (#12470, code-critic HIGH): a worker that is slow to say hello is
/// not an absent one; allowing on a timeout bypasses the routing ruling.
/// What: a worker that never sends its hello gives `worker_timeout`, and the
/// PDF and Office deny stays.
/// Test: This is the test.
#[test]
fn converted_read_is_denied_when_the_worker_never_says_hello() {
    let f = Fixture::new();
    std::fs::write(
        f.tmp.path().join("config.toml"),
        "[convert]\nstart_timeout_ms = 300\n",
    )
    .unwrap();
    // Builtins only: the hook's PATH holds no `cat`, and a worker that exits
    // is `worker_crashed`, not a missing hello.
    let silent = shell_script(
        f.tmp.path(),
        "worker-silent",
        "while read -r _; do :; done\n",
    );
    for name in ["a.pdf", "b.DOCX", "c.pptx"] {
        let out = f.run_with_worker(&read_input(&f.doc(name)), true, &silent);
        assert!(
            decision(&out).is_some(),
            "{name} allowed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
