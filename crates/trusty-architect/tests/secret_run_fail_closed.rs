//! #12295 W3f-1: secret-run's error paths fail closed, and no secret leaks.
//!
//! The secret always comes from a stub: either a stub [`Proc`] or a shell
//! stand-in named by `ARCHITECT_SECRET_CMD`. No `tm secrets` or Keychain
//! call is made (HOLD D78).

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use trusty_architect::secrets_client::{Call, Options, Proc, Reply, SystemProc, secret_run};

const SECRET: &str = "stub-Secret-Value-9f3c";

/// One recorded call: argv and env.
type Recorded = (Vec<String>, Vec<(String, String)>);

/// The secret command answers `SECRET` (or `secret`), the child answers `child`.
struct Stub {
    calls: Mutex<Vec<Recorded>>,
    secret: fn() -> Reply,
    child: fn() -> Reply,
}

impl Proc for Stub {
    fn run(&self, call: &Call<'_>) -> Reply {
        self.calls
            .lock()
            .expect("lock")
            .push((call.argv.to_vec(), call.env.to_vec()));
        if call.argv[0] == "/stub/secret" {
            (self.secret)()
        } else {
            (self.child)()
        }
    }
}

fn done(code: i32, stdout: &str, stderr: &str) -> Reply {
    Reply::Done {
        code,
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
    }
}

fn secret_ok() -> Reply {
    done(0, &format!("{SECRET}\n"), "")
}

fn run(
    proc: &dyn Proc,
    env: &[(&str, &str)],
    args: &[&str],
) -> trusty_architect::spec_drift::Outcome {
    let opts = Options {
        environ: env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        cwd: PathBuf::from("/"),
        checkout: None,
        proc,
    };
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    secret_run::run(&args, &opts)
}

const CMD: (&str, &str) = ("ARCHITECT_SECRET_CMD", "/stub/secret");

/// Why: the stub value must reach the child's environment and nothing else.
/// What: the child echoes the value whole, a 10-character fragment of it and
/// a URL credential on both streams; neither stream holds the value or any
/// 8-character window of it, and the child's argv never held it.
/// Test: this test.
#[test]
fn secret_run_never_prints_the_secret() {
    let s = Stub {
        calls: Mutex::new(Vec::new()),
        secret: secret_ok,
        child: || {
            let text = format!("v={SECRET} f={} u=https://me:{SECRET}@h\n", &SECRET[5..15]);
            done(0, &text, &text)
        },
    };
    let out = run(
        &s,
        &[CMD, ("CI", "1")],
        &["--project", "/", "--env", "TOKEN=K", "--", "child"],
    );
    assert_eq!(out.code, 0);
    for stream in [&out.stdout, &out.stderr] {
        let chars: Vec<char> = SECRET.chars().collect();
        for w in chars.windows(8) {
            let frag: String = w.iter().collect();
            assert!(
                !stream.contains(&frag),
                "fragment {frag:?} leaked in {stream:?}"
            );
        }
    }
    assert_eq!(
        out.stdout,
        "v=[REDACTED] f=[REDACTED] u=https://[REDACTED]@h\n"
    );
    let calls = s.calls.lock().expect("lock");
    let (argv, env) = &calls[1];
    assert!(argv.iter().all(|a| !a.contains(SECRET)));
    assert!(env.contains(&("TOKEN".to_owned(), SECRET.to_owned())));
    assert!(!env.iter().any(|(k, _)| k == "CI"));
}

/// Why: HOLD D78; with no operator command the port refuses, never the Keychain.
/// What: `ARCHITECT_SECRET_CMD` unset: exit 2, the key named, no process run.
/// Test: this test.
#[test]
fn secret_run_refuses_without_the_command() {
    let s = Stub {
        calls: Mutex::new(Vec::new()),
        secret: secret_ok,
        child: || done(0, "", ""),
    };
    let out = run(&s, &[], &["--project", "/", "--env", "K", "--", "child"]);
    assert_eq!(out.code, 2);
    assert_eq!(
        out.stderr,
        "secret-run: key K: the secrets source needs ARCHITECT_SECRET_CMD (the port reads no Keychain)\n"
    );
    assert!(s.calls.lock().expect("lock").is_empty());
}

/// Why: a failing secret command must not echo what it printed, and the child must not run.
/// What: the command exits 3 with the secret on both streams.
/// Test: this test.
#[test]
fn secret_run_command_failure_names_the_key_only() {
    let s = Stub {
        calls: Mutex::new(Vec::new()),
        secret: || done(3, SECRET, SECRET),
        child: || done(0, "", ""),
    };
    let out = run(&s, &[CMD], &["--project", "/", "--env", "K", "--", "child"]);
    assert_eq!(out.code, 2);
    assert_eq!(
        out.stderr,
        "secret-run: key K: the secret command failed for key K (exit 3)\n"
    );
    assert_eq!(s.calls.lock().expect("lock").len(), 1, "the child ran");
}

/// Why: #12295, a non-finite `--timeout` refuses (the script raised a traceback).
/// What: `nan` and `inf` exit 2 and the child never runs.
/// Test: this test.
#[test]
fn secret_run_refuses_a_non_finite_timeout() {
    for t in ["nan", "inf"] {
        let s = Stub {
            calls: Mutex::new(Vec::new()),
            secret: secret_ok,
            child: || done(0, "", ""),
        };
        let out = run(
            &s,
            &[CMD],
            &["--project", "/", "--timeout", t, "--", "child"],
        );
        assert_eq!(out.code, 2, "{t}");
        assert_eq!(
            out.stderr,
            "secret-run: --timeout must be a finite number of seconds\n"
        );
        assert!(
            s.calls.lock().expect("lock").is_empty(),
            "{t}: the child ran"
        );
    }
}

/// Why: #12295 SECURITY; a short password inside a URL-shaped value must not
/// leak when the child prints it apart from the URL.
/// What: the value `postgres://u:pw@h/db`; the child prints `pw` alone.
/// Test: this test.
#[test]
fn secret_run_scrubs_a_short_url_password() {
    let s = Stub {
        calls: Mutex::new(Vec::new()),
        secret: || done(0, "postgres://u:pw@h/db\n", ""),
        child: || done(0, "token pw end\n", ""),
    };
    let out = run(
        &s,
        &[CMD],
        &["--project", "/", "--env", "U=K", "--", "child"],
    );
    assert_eq!(out.stdout, "token [REDACTED] end\n");
}

/// Why: the timeout must kill the whole process group (a grandchild too) and
/// keep the output captured so far.
/// What: a real `/bin/sh` prints, backgrounds a sleeping grandchild and
/// sleeps; `--timeout 1` returns 124 with the early line, well before the sleeps end.
/// Test: this test.
#[test]
fn secret_run_timeout_kills_the_group_and_keeps_output() {
    let start = Instant::now();
    let out = run(
        &SystemProc,
        &[("PATH", "/usr/bin:/bin")],
        &[
            "--project",
            "/",
            "--timeout",
            "1",
            "--",
            "/bin/sh",
            "-c",
            "echo early; (sleep 60; echo late) & sleep 60",
        ],
    );
    assert_eq!(out.code, 124);
    assert_eq!(out.stdout, "early\n");
    assert_eq!(
        out.stderr,
        "secret-run: killed the process group after 1 s\n"
    );
    assert!(
        start.elapsed() < Duration::from_secs(50),
        "took {:?}",
        start.elapsed()
    );
}

/// Why: #12295 parity; `_check_key` ran before the secret backend, so a key
/// shaped like an option or overlong never reached its argv (argv injection).
/// What: a real `ARCHITECT_SECRET_CMD` script that writes a marker file; keys
/// `--help`, `-h`, 257 characters and one with a newline exit 2 with the
/// `_check_key` text, and neither the script nor the child ever runs.
/// Test: this test.
#[test]
fn secret_run_refuses_a_bad_key_before_the_secret_command() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("secret-cmd-ran");
    let child_marker = dir.path().join("child-ran");
    let script = dir.path().join("secret-cmd.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n/usr/bin/touch '{}'\necho value\n",
            marker.display()
        ),
    )
    .expect("write script");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let cmd = format!("'{}'", script.display());
    let child = format!("/usr/bin/touch '{}'", child_marker.display());
    let long = "a".repeat(257);
    for key in ["--help", "-h", long.as_str(), "a\nb"] {
        let spec = format!("X={key}");
        let out = run(
            &SystemProc,
            &[("ARCHITECT_SECRET_CMD", &cmd), ("PATH", "/usr/bin:/bin")],
            &[
                "--project",
                "/",
                "--env",
                &spec,
                "--",
                "/bin/sh",
                "-c",
                &child,
            ],
        );
        assert_eq!(out.code, 2, "{key:?}: {out:?}");
        assert_eq!(
            out.stderr,
            format!(
                "secret-run: key {key}: key must be 1-256 of [A-Za-z0-9_.-], \
                 starting with a letter or digit\n"
            ),
            "{key:?}"
        );
        assert!(!marker.exists(), "{key:?}: the secret command ran");
        assert!(!child_marker.exists(), "{key:?}: the child ran");
    }
}
