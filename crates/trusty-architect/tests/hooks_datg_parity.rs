//! #12599 PR 3: the datg SessionStart hook, routed, against the Python.
//!
//! Why: Architect ruling 13:38Z B: the port's output is byte for byte what
//! `datg-hook.sh` over `datg.py hook` prints today. `fixtures/hooks/
//! golden_datg.json` holds what the frozen scripts printed and spilled on
//! synthetic ledgers (`fixtures/hooks/gen_datg.py`).
//! What: each case rebuilds its checkout at the golden's path length (the
//! 1400-character cut lands in text that names the checkout), runs the
//! embedded `datg-session-start` rule through the router with a fixed
//! clock, the case's tmux answer and a synthetic owner name of the
//! golden's length, and compares stdout and the spill file. The binary
//! case routes a SessionStart with every embedded rule.
//! Test: `datg_start_matches_python_goldens`,
//! `a_datg_start_error_prints_nothing_and_names_it`,
//! `the_routed_session_start_runs_datg_start_in_tm_architect_only`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::hooks::cli::{self, Printed};
use trusty_architect::hooks::live_writes::SystemEffects;
use trusty_architect::hooks::route::{self, run_with};
use trusty_architect::hooks::rules::{RuleSet, load};
use trusty_architect::secondary::cli::Options;

const RULE_ID: &str = "datg-session-start";
const SPILL: &str = ".trusty-mpm/datg-session-start.txt";
const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-hooks");

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks/golden_datg.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("golden")).expect("golden json")
}

/// A checkout whose path has `len` characters; the temp dir holds it.
fn checkout(len: usize) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path().canonicalize().expect("canonical");
    let pad = len - root.to_str().expect("utf-8 path").len() - "/w".len();
    let w = root.join(format!("w{}", "x".repeat(pad)));
    std::fs::create_dir_all(&w).expect("checkout");
    std::fs::write(w.join("ARCHITECT.md"), "synthetic\n").expect("marker");
    assert_eq!(w.to_str().expect("utf-8 path").len(), len);
    (dir, w)
}

/// The case's world: its ledger files and, when asked, the spill directory.
fn world(g: &Value, case: &Value) -> (tempfile::TempDir, PathBuf) {
    let (dir, w) = checkout(usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len"));
    match &case["spill_dir"] {
        Value::Bool(true) => std::fs::create_dir_all(w.join(".trusty-mpm")).expect("spill dir"),
        // #12599: the spill path is a non-empty directory, so its write fails.
        Value::String(s) if s == "dir" => {
            std::fs::create_dir_all(w.join(SPILL).join("keep")).expect("spill as dir");
        }
        _ => {}
    }
    for (rel, text) in case["files"].as_object().expect("files") {
        let p = w.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("ledger dir");
        std::fs::write(&p, text.as_str().expect("text")).expect("ledger file");
    }
    (dir, w)
}

/// The routed run of the embedded `datg_start` rule alone, in `w`.
fn routed(g: &Value, case: &Value, w: Option<&Path>, owner: &str) -> Printed {
    let tmux = case["tmux"].as_str().map(str::to_owned);
    let mut vars = vec![("ARCHITECT_OWNER_NAME", owner.to_owned())];
    if tmux.is_some() {
        vars.push(("TMUX_PANE", "%1".to_owned()));
    }
    let env = move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
    let pane = |_: &str| tmux.clone();
    let cwd = w.map_or_else(|| PathBuf::from("/nonexistent"), Path::to_path_buf);
    let deps = cli::Deps {
        env: &env,
        cwd: &cwd,
        checkout: w,
        clock: Arc::new(FakeClock::new(g["now"].as_f64().expect("now"))),
        pane_session: &pane,
        effects: &SystemEffects,
    };
    let session = |_: Option<Duration>| tmux.clone();
    let guard = Options::resolve(Vec::new(), w.map(Path::to_path_buf));
    let r = route::Deps {
        hooks: &deps,
        session: &session,
        guard: &guard,
        started: Instant::now(),
    };
    let mut set: RuleSet = load(w).0;
    set.rules.retain(|r| r.id == RULE_ID);
    run_with(case["stdin"].as_str().expect("stdin").as_bytes(), &set, &r)
}

fn owner(g: &Value) -> String {
    "Q".repeat(usize::try_from(g["owner_len"].as_u64().expect("owner_len")).expect("len"))
}

fn fill(s: &str, w: &Path, owner: &str) -> String {
    s.replace("<W>", w.to_str().expect("utf-8 path"))
        .replace("<OWNER>", owner)
}

/// Why: ruling B: the routed port prints and spills what the shell and
/// `datg.py` do, cut or not, reminders, per-PM directory, gate and error
/// arms alike.
/// What: per golden case, stdout and the spill file (absent when the
/// script wrote none) are byte for byte the Python's.
/// Test: this test.
#[test]
fn datg_start_matches_python_goldens() {
    let g = golden();
    let owner = owner(&g);
    let mut misses = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let (_d, w) = world(&g, case);
        let out = routed(&g, case, Some(&w), &owner);
        let want = fill(case["stdout"].as_str().expect("stdout"), &w, &owner);
        if out.stdout != want {
            misses.push(format!(
                "{name}: stdout\n got: {}\nwant: {want}",
                out.stdout
            ));
        }
        let spill = std::fs::read_to_string(w.join(SPILL)).ok();
        let want = case["spill"].as_str().map(|s| fill(s, &w, &owner));
        if spill != want {
            misses.push(format!("{name}: spill\n got: {spill:?}\nwant: {want:?}"));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

fn case<'g>(g: &'g Value, name: &str) -> &'g Value {
    g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == name)
        .expect(name)
}

/// Why: the rule is `fail_open`, as the shell is: an error must never
/// print, and the port names what the script swallows.
/// What: a malformed ledger prints nothing and one `datg-start: ledger:`
/// stderr line; an unwritable spill prints the uncut document and a
/// `cannot write` line, and a failed rename leaves no `.tmp` file and the
/// spill path as it was; no checkout prints nothing and says so; a
/// ledger `summary` cannot index prints nothing and names it.
/// Test: this test.
#[test]
fn a_datg_start_error_prints_nothing_and_names_it() {
    let g = golden();
    let owner = owner(&g);
    let bad = case(&g, "malformed-state");
    let (_d, w) = world(&g, bad);
    let out = routed(&g, bad, Some(&w), &owner);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr
            .contains("trusty-architect-hooks: datg-start: ledger: "),
        "{}",
        out.stderr
    );
    let unspilled = case(&g, "long-no-spill-dir");
    let (_e, w) = world(&g, unspilled);
    let out = routed(&g, unspilled, Some(&w), &owner);
    assert_eq!(
        out.stdout,
        fill(unspilled["stdout"].as_str().expect("stdout"), &w, &owner)
    );
    assert!(
        out.stderr.contains("datg-session-start.txt: cannot write"),
        "{}",
        out.stderr
    );
    // #12599: the atomic spill: the rename over a directory fails.
    let blocked = case(&g, "spill-is-dir");
    let (_f, w) = world(&g, blocked);
    let out = routed(&g, blocked, Some(&w), &owner);
    assert_eq!(
        out.stdout,
        fill(blocked["stdout"].as_str().expect("stdout"), &w, &owner)
    );
    assert!(out.stderr.contains("cannot write"), "{}", out.stderr);
    assert!(!w.join(format!("{SPILL}.tmp")).exists(), "tmp left behind");
    assert!(w.join(SPILL).join("keep").is_dir(), "spill path changed");
    let out = routed(&g, case(&g, "short"), None, &owner);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr.contains("no Architect checkout"),
        "{}",
        out.stderr
    );
    let keyless = case(&g, "goal-without-status");
    let (_h, w) = world(&g, keyless);
    let out = routed(&g, keyless, Some(&w), &owner);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr.contains("raised: summary: KeyError: 'status'"),
        "{}",
        out.stderr
    );
}

fn bin(stdin: &str, w: &Path) -> Output {
    let mut child = Command::new(BIN)
        .current_dir(w)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", w)
        .env("ARCHITECT_OWNER_NAME", "Ann")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        use std::io::Write as _;
        let mut pipe = child.stdin.take().expect("stdin");
        pipe.write_all(stdin.as_bytes()).expect("write stdin");
    }
    child.wait_with_output().expect("wait")
}

/// Why: ruling A: the session gate is the rule's `session_name`
/// predicate; another PM's session must not get the Architect's ledger.
/// What: the binary with no verb, every embedded rule, a SessionStart in
/// tm-architect (the payload names the session; no `$TMUX`) carries the
/// DATG rules beside the IL rules; in another session nothing (#12599
/// PR 4: the IL rules are gated on tm-architect too, as `ilio-start.sh` is).
/// Test: this test.
#[test]
fn the_routed_session_start_runs_datg_start_in_tm_architect_only() {
    let g = golden();
    let (_d, w) = world(&g, case(&g, "short"));
    let run = |session: &str| {
        let payload = json!({"hook_event_name": "SessionStart", "source": "startup", "session_name": session});
        let out = bin(&payload.to_string(), &w);
        assert_eq!(out.status.code(), Some(0));
        out
    };
    let start = |session: &str| {
        let out = run(session);
        let v: Value = serde_json::from_slice(&out.stdout).expect("one JSON document");
        let ctx = v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .expect("context")
            .to_owned();
        (ctx, String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (ctx, stderr) = start("tm-architect");
    assert!(ctx.starts_with("IL response model"), "{ctx}");
    assert!(ctx.contains("\nDATG rules (state: "), "{ctx}\n{stderr}");
    assert!(ctx.contains("IL DIGEST tm-architect (fx)"), "{ctx}");
    let other = run("tm-other");
    assert!(
        other.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&other.stdout)
    );
}
