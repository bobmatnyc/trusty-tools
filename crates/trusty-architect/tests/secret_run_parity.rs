//! #12295 W3f-1: the secret-run goldens replay against the port.
//!
//! `fixtures/secrets_client/gen_secret_run.py` ran the frozen `secret-run.py`
//! (P2 freeze `0fbbc81eed`) through `runner.py`, whose resolver reads
//! `<W>/secrets/<KEY>` (no Keychain read, HOLD D78). Each case here rebuilds
//! the world and runs `secrets_client::secret_run::run` with the same argv
//! and environment; the port resolves through `ARCHITECT_SECRET_CMD`, a
//! shell stand-in that prints the same file. Stdout, stderr and the exit
//! code must match, except the [`DEPARTURES`] (see the README).

mod golden_source;

use std::path::{Path, PathBuf};

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::secrets_client::{Options, SystemProc, secret_run};

fn golden() -> Value {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/secrets_client/secret_run.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// `(case, stdout)` the port prints on purpose. #12295 SECURITY: the
/// password of a URL-shaped value is scrubbed whole, so `pw` printed apart
/// from its URL no longer reaches the caller.
const DEPARTURES: [(&str, &str); 1] = [("url-value", "[REDACTED]\n[REDACTED]@h/db\n[REDACTED]@\n")];

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    w: String,
    env: Vec<(String, String)>,
}

fn build(g: &Value) -> World {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let len = usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len");
    let pad = len
        .checked_sub(base.to_string_lossy().chars().count() + 1)
        .expect("the temp dir path is longer than the golden's w_len");
    let root = base.join("w".repeat(pad));
    std::fs::create_dir(&root).expect("mkdir");
    let w = root.to_string_lossy().into_owned();
    for (rel, text) in g["files"].as_object().expect("files") {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    let env = g["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
        .collect();
    World {
        _dir: dir,
        root,
        w,
        env,
    }
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the freeze and `secret-run.py`.
/// Test: this test.
#[test]
fn secret_run_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert!(g["source"]["scripts"].get("secret-run.py").is_some());
}

/// Why: the port is a drop-in only if every recorded case answers as the script did.
/// What: runs each case on a fresh world; no secret value reaches either stream.
/// Test: this test.
#[test]
fn secret_run_goldens_replay_against_the_port() {
    let g = golden();
    let secrets: Vec<String> = g["secrets"]
        .as_object()
        .expect("secrets")
        .values()
        .map(|v| v.as_str().expect("v").to_owned())
        .collect();
    let mut problems = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let wd = build(&g);
        let args: Vec<String> = case["args"]
            .as_array()
            .expect("args")
            .iter()
            .map(|a| a.as_str().expect("arg").replace("<W>", &wd.w))
            .collect();
        let opts = Options {
            environ: wd.env.clone(),
            cwd: wd.root.clone(),
            checkout: None,
            proc: &SystemProc,
        };
        let out = secret_run::run(&args, &opts);
        let (stdout, stderr) = (
            out.stdout.replace(&wd.w, "<W>"),
            out.stderr.replace(&wd.w, "<W>"),
        );
        for s in secrets.iter().filter(|s| s.len() >= 8) {
            if stdout.contains(s.as_str()) || stderr.contains(s.as_str()) {
                problems.push(format!("{name}: a secret reached the output"));
            }
        }
        let want_out = DEPARTURES
            .iter()
            .find(|d| d.0 == name)
            .map_or_else(|| case["stdout"].as_str().expect("out"), |d| d.1);
        if stdout != want_out {
            problems.push(format!(
                "{name}: stdout\n got {stdout:?}\nwant {want_out:?}"
            ));
        }
        if stderr != case["stderr"].as_str().expect("err") {
            problems.push(format!(
                "{name}: stderr\n got {stderr:?}\nwant {}",
                case["stderr"]
            ));
        }
        // `main()` returns the child's code (`-9` for SIGKILL); the process
        // exit the golden recorded is its low byte, as `sys.exit` gives.
        if i64::from(out.code & 0xFF) != case["code"].as_i64().expect("code") {
            problems.push(format!("{name}: code {} want {}", out.code, case["code"]));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: the shipped binary must route the verb to the port, and exit as `sys.exit` does.
/// What: `trusty-architect-cli-profile secret-run` on the `killed` case exits 247.
/// Test: this test.
#[test]
fn the_binary_runs_secret_run() {
    let g = golden();
    let wd = build(&g);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-cli-profile"))
        .env_clear()
        .envs(wd.env.iter().cloned())
        .args([
            "secret-run",
            "--project",
            &wd.w,
            "--env",
            "K2",
            "--",
            "/bin/sh",
            "-c",
            "echo \"$K2\"; kill -9 $$",
        ])
        .output()
        .expect("run");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "[REDACTED]\n");
    assert_eq!(out.status.code(), Some(247));
}
