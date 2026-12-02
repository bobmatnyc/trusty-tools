//! #12295 W3f-1: db-ro's error paths fail closed, and no secret leaks.
//!
//! Every test runs against a stub [`Proc`]: no real psql, neonctl, vercel,
//! `tm secrets` or Keychain call is made (HOLD D78). The stub records each
//! call so a test can prove what never ran.

use std::path::PathBuf;
use std::sync::Mutex;

use trusty_architect::secrets_client::{Call, Options, Proc, Reply, dbro};

const SECRET: &str = "stub-Secret-Value-9f3c";

fn url() -> String {
    format!("postgres://app:{SECRET}@ep-a-1-pooler.r.example.test/db")
}

/// One recorded call: argv, env, stdin.
type Recorded = (Vec<String>, Vec<(String, String)>, Option<String>);

/// Answers by program name; records argv, env and stdin of every call.
struct Stub {
    calls: Mutex<Vec<Recorded>>,
    answer: fn(&[String]) -> Reply,
}

impl Proc for Stub {
    fn run(&self, call: &Call<'_>) -> Reply {
        self.calls.lock().expect("lock").push((
            call.argv.to_vec(),
            call.env.to_vec(),
            call.input.map(str::to_owned),
        ));
        (self.answer)(call.argv)
    }
}

fn done(code: i32, stdout: &str, stderr: &str) -> Reply {
    Reply::Done {
        code,
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
    }
}

fn run(stub: &Stub, env: &[(&str, &str)], args: &[&str]) -> trusty_architect::spec_drift::Outcome {
    let opts = Options {
        environ: env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        cwd: PathBuf::from("/"),
        checkout: None,
        proc: stub,
    };
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    dbro::run(&args, &opts)
}

fn stub(answer: fn(&[String]) -> Reply) -> Stub {
    Stub {
        calls: Mutex::new(Vec::new()),
        answer,
    }
}

fn programs(s: &Stub) -> Vec<String> {
    s.calls
        .lock()
        .expect("lock")
        .iter()
        .map(|c| c.0[0].clone())
        .collect()
}

const SECRETS: [&str; 6] = [
    "query", "select 1", "--source", "secrets", "--key", "DB_URL",
];

/// Why: HOLD D78; the port must never fall back to the Keychain.
/// What: with `ARCHITECT_SECRET_CMD` unset, the `secrets` source refuses
/// (exit 2) and no process runs at all.
/// Test: this test.
#[test]
fn dbro_secrets_source_refuses_without_the_command() {
    let s = stub(|_| done(0, "", ""));
    let out = run(&s, &[], &SECRETS);
    assert_eq!(out.code, 2);
    assert_eq!(
        out.stderr,
        "db-ro: the secrets source needs ARCHITECT_SECRET_CMD (the port reads no Keychain)\n"
    );
    assert!(programs(&s).is_empty(), "{:?}", programs(&s));
}

/// Why: a secret command that fails must not echo what it printed.
/// What: the stub command exits 1 with the secret on stdout and stderr; the
/// refusal names the key only.
/// Test: this test.
#[test]
fn secret_command_failure_names_the_key_only() {
    let s = stub(|_| done(1, SECRET, SECRET));
    let out = run(&s, &[("ARCHITECT_SECRET_CMD", "/stub/secret")], &SECRETS);
    assert_eq!(out.code, 2);
    assert_eq!(
        out.stderr,
        "db-ro: the secret command failed for key DB_URL (exit 1)\n"
    );
    assert!(!out.stdout.contains(SECRET) && !out.stderr.contains(SECRET));
    let calls = s.calls.lock().expect("lock");
    assert_eq!(calls[0].0, ["/stub/secret", "/", "DB_URL"]);
}

/// Why: the stub value must not reach any output stream on the happy path either.
/// What: the secret command answers the URL; psql echoes the password on
/// stdout and stderr; nothing of it survives, and psql got it in `PGPASSWORD` only.
/// Test: this test.
#[test]
fn dbro_query_never_prints_the_secret() {
    let s = stub(|argv| match argv[0].as_str() {
        "/stub/secret" => done(0, &url(), ""),
        _ => done(
            0,
            &format!("a,b\n1,{SECRET}\n"),
            &format!("notice {SECRET}\n"),
        ),
    });
    let out = run(&s, &[("ARCHITECT_SECRET_CMD", "/stub/secret")], &SECRETS);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "# source=secrets key=DB_URL endpoint=ep-a-1 database=db role=app\na\tb\n1\t[redacted]\n"
    );
    assert!(!out.stdout.contains(SECRET) && !out.stderr.contains(SECRET));
    let calls = s.calls.lock().expect("lock");
    let (argv, env, input) = &calls[1];
    assert!(
        argv.iter().all(|a| !a.contains(SECRET)),
        "argv carries the secret"
    );
    let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(get("PGPASSWORD"), Some(SECRET));
    assert_eq!(get("PGHOST"), Some("ep-a-1.r.example.test"));
    assert!(
        input
            .as_deref()
            .is_some_and(|i| i.starts_with("BEGIN READ ONLY;\n"))
    );
}

/// Why: db-ro must be unable to write: the guard refuses a write before any
/// source is read, and every statement that runs is wrapped read-only.
/// What: an INSERT, a CTE with DELETE and a SELECT ... FOR UPDATE all exit 2
/// with no process run; a SELECT runs with `default_transaction_read_only=on`
/// in `PGOPTIONS` and inside `BEGIN READ ONLY ... ROLLBACK`.
/// Test: this test.
#[test]
fn dbro_refuses_a_write_and_runs_reads_read_only() {
    for sql in [
        "insert into t values (1)",
        "with x as (delete from t returning *) select * from x",
        "select * from t for update",
    ] {
        let s = stub(|_| done(0, &url(), ""));
        let out = run(
            &s,
            &[("ARCHITECT_SECRET_CMD", "/stub/secret")],
            &["query", sql, "--source", "secrets", "--key", "K"],
        );
        assert_eq!(out.code, 2, "{sql}");
        assert!(
            out.stderr.starts_with("db-ro: refused:"),
            "{sql}: {}",
            out.stderr
        );
        assert!(programs(&s).is_empty(), "{sql}: a process ran");
    }
    let s = stub(|argv| match argv[0].as_str() {
        "/stub/secret" => done(0, &url(), ""),
        _ => done(0, "x\n1\n", ""),
    });
    let out = run(
        &s,
        &[("ARCHITECT_SECRET_CMD", "/stub/secret")],
        &["query", "select 1 x", "--source", "secrets", "--key", "K"],
    );
    assert_eq!(out.code, 0);
    let calls = s.calls.lock().expect("lock");
    let (_, env, input) = &calls[1];
    let opts = env
        .iter()
        .find(|(k, _)| k == "PGOPTIONS")
        .map(|(_, v)| v.as_str());
    assert_eq!(
        opts,
        Some("-c default_transaction_read_only=on -c statement_timeout=15000")
    );
    assert_eq!(
        input.as_deref(),
        Some("BEGIN READ ONLY;\nSET LOCAL statement_timeout = 15000;\nselect 1 x;\nROLLBACK;\n")
    );
}

/// Why: #12295, an unexpected neonctl JSON shape refuses (the script raised a traceback, exit 1).
/// What: an endpoints list holding numbers exits 2 with a fixed text.
/// Test: this test.
#[test]
fn dbro_neon_list_of_unexpected_shape_refuses() {
    let s = stub(|argv| match argv.get(1).map(String::as_str) {
        Some("connection-string") => done(0, &url(), ""),
        _ => done(0, "[1, 2]", ""),
    });
    let out = run(
        &s,
        &[],
        &[
            "whereis",
            "--source",
            "neon",
            "--neon-project",
            "p",
            "--branch",
            "b",
        ],
    );
    assert_eq!(out.code, 2);
    assert!(
        out.stderr
            .ends_with("db-ro: neonctl endpoints list returned an unexpected shape\n"),
        "{}",
        out.stderr
    );
}

/// Why: #12295, a client that cannot start for a reason other than "not
/// found" refuses with exit 2 (the script raised a traceback, exit 1).
/// What: psql answers `NotExecutable`.
/// Test: this test.
#[test]
fn dbro_psql_that_cannot_start_refuses() {
    let s = stub(|argv| match argv[0].as_str() {
        "neonctl" => done(0, &url(), ""),
        _ => Reply::NotExecutable,
    });
    let out = run(
        &s,
        &[],
        &[
            "query",
            "select 1",
            "--source",
            "neon",
            "--neon-project",
            "p",
            "--branch",
            "b",
        ],
    );
    assert_eq!(out.code, 2);
    assert!(
        out.stderr.ends_with("db-ro: psql could not start\n"),
        "{}",
        out.stderr
    );
}

/// Why: the pulled env file holds every Vercel secret; it must not outlive the call.
/// What: `vercel env pull` fails; the private temp dir under `TMPDIR` is gone.
/// Test: this test.
#[test]
fn vercel_temp_dir_is_removed_on_failure() {
    let tmp = tempfile::tempdir().expect("tmp");
    let proj = tempfile::tempdir().expect("proj");
    std::fs::create_dir(proj.path().join(".vercel")).expect("mkdir");
    std::fs::write(proj.path().join(".vercel/project.json"), "{}").expect("write");
    let s = stub(|_| done(1, "", ""));
    let t = tmp.path().to_string_lossy().into_owned();
    let p = proj.path().to_string_lossy().into_owned();
    let out = run(
        &s,
        &[("TMPDIR", &t)],
        &[
            "whereis",
            "--source",
            "vercel",
            "--key",
            "K",
            "--project-path",
            &p,
        ],
    );
    assert_eq!(out.code, 2);
    assert_eq!(std::fs::read_dir(tmp.path()).expect("dir").count(), 0);
    assert_eq!(programs(&s), ["vercel"]);
}
