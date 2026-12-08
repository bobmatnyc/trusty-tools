//! #12287: every failure branch of the lifecycle refuses, fails the step or exits nonzero.
//!
//! A preflight read that fails is a refusal and a live run changes nothing;
//! a live step that fails stops the run with every later step left
//! unexecuted; an exception ends the CLI with exit 1 and the dashboard with
//! a 500; a run that panics is a failed job. None of these turns into an
//! allow, a default, or a warning while state advances.

mod lifecycle_support;

use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex, mpsc};

use lifecycle_support::{Fake, World, ctx, git, world};
use serde_json::{Value, json};
use trusty_architect::lifecycle::cli::run;
use trusty_architect::lifecycle::dashboard::{CtxFactory, Lifecycle, handle};
use trusty_architect::lifecycle::{Ctx, Index, LifecycleError, Plan, Ports, Ran, Row, execute};

fn codes(p: &Plan) -> Vec<&str> {
    p.refusals.iter().map(|r| r.code.as_str()).collect()
}

fn step<'a>(p: &'a Plan, name: &str) -> (&'a str, &'a str) {
    let s = p.steps.iter().find(|s| s.step == name).unwrap();
    (s.status.as_str(), s.detail.as_str())
}

fn untouched(w: &World) {
    assert!(std::path::Path::new(&w.root).is_dir(), "the checkout moved");
    assert!(
        !std::path::Path::new(&format!("{}/ledger.jsonl", w.w)).exists(),
        "a ledger row was written"
    );
    assert!(
        !std::path::Path::new(&format!("{}/state.json", w.w)).exists(),
        "the state advanced"
    );
}

/// Why: #12287 departure, a nonzero `git status` read as "clean" let a
/// broken worktree through. What: a worktree whose directory is gone refuses.
/// Test: this test.
#[test]
fn a_failing_git_read_refuses() {
    let w = world();
    git(
        &w.root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            &format!("{}/wt", w.w),
        ],
    );
    std::fs::remove_dir_all(format!("{}/wt", w.w)).unwrap();
    let (fake, st) = Fake::new(&w);
    let mut cx = ctx(&w, fake);
    let p = execute(&mut cx, "archive", "o/proj", true, None, None).unwrap();
    assert_eq!(codes(&p), vec!["git-unreadable"], "{:?}", p.refusals);
    assert!(
        p.refusals[0]
            .detail
            .starts_with(&format!("git status --porcelain failed in {}/wt: ", w.w))
    );
    assert_eq!(p.ok, Some(false));
    assert!(st.lock().unwrap().calls.iter().all(|c| c[0] != "push"));
    untouched(&w);
}

/// Why: #12287 departures: an unreadable tmux, pin file or palaces directory
/// read as "nothing there". What: each one refuses, and the live run stops.
/// Test: this test.
#[test]
fn lifecycle_departures_hold() {
    let w = world();
    let (fake, st) = Fake::new(&w);
    st.lock().unwrap().tmux_error =
        Some("tmux list-panes failed: server exited unexpectedly".into());
    let mut cx = ctx(&w, fake);
    let p = execute(&mut cx, "archive", "o/proj", true, None, None).unwrap();
    assert_eq!(codes(&p), vec!["sessions-unreadable"]);
    untouched(&w);
    st.lock().unwrap().tmux_error = None;

    let pin = format!("{}/.trusty-tools", w.root);
    std::fs::create_dir_all(format!("{pin}/trusty-memory.yaml")).unwrap();
    let p = execute(&mut cx, "archive", "o/proj", false, None, None).unwrap();
    assert!(codes(&p).contains(&"memory-unreadable"), "{:?}", p.refusals);
    assert_eq!(p.token, None);
    std::fs::remove_dir_all(&pin).unwrap();

    let pals = format!("{}/palaces", w.w);
    std::fs::set_permissions(&pals, std::fs::Permissions::from_mode(0o000)).unwrap();
    let p = execute(&mut cx, "archive", "o/proj", true, None, None);
    std::fs::set_permissions(&pals, std::fs::Permissions::from_mode(0o755)).unwrap();
    let p = p.unwrap();
    assert_eq!(codes(&p), vec!["memory-unreadable"], "{:?}", p.refusals);
    untouched(&w);
}

/// Why: #12287 departure, a state file whose `projects` was not an object
/// read as empty and the next save wrote over it. What: planning raises,
/// the CLI exits 1, nothing moves and the file is left as it was.
/// Test: this test.
#[test]
fn a_malformed_state_file_stops_the_run() {
    let w = world();
    let state = format!("{}/state.json", w.w);
    std::fs::write(&state, r#"{"projects": ["kept"]}"#).unwrap();
    let (fake, _) = Fake::new(&w);
    let mut cx = Some(ctx(&w, fake));
    let out = run(
        &["archive".into(), "o/proj".into(), "--live".into()],
        || Ok(cx.take().unwrap()),
    );
    assert_eq!(out.code, 1);
    assert!(out.stderr.starts_with("ValueError: "), "{}", out.stderr);
    assert_eq!(out.stdout, "");
    assert!(std::path::Path::new(&w.root).is_dir());
    assert_eq!(
        std::fs::read_to_string(&state).unwrap(),
        r#"{"projects": ["kept"]}"#
    );
}

/// Why: a live step that fails must stop the run before anything later.
/// What: a refused push fails `sync`; a failed index removal fails `search`;
/// a palace that will not copy fails `memory`. Each leaves the checkout,
/// state and ledger untouched and every later step unexecuted.
/// Test: this test.
#[test]
fn a_failed_step_stops_every_later_step() {
    // A push the remote refuses.
    let w = world();
    lifecycle_support::commit(&w.root, "b.txt", "ahead");
    let hook = format!("{}/remote.git/hooks/pre-receive", w.w);
    std::fs::write(&hook, "#!/bin/sh\necho refused-by-hook >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (fake, _) = Fake::new(&w);
    let p = execute(&mut ctx(&w, fake), "archive", "o/proj", true, None, None).unwrap();
    assert_eq!(step(&p, "sync").0, "failed");
    assert!(
        step(&p, "sync").1.starts_with("push main: "),
        "{}",
        step(&p, "sync").1
    );
    assert_eq!(p.done, Some(vec!["preflight".to_owned()]));
    assert_eq!(step(&p, "directory").0, "planned");
    untouched(&w);

    // An index removal that fails.
    let w = world();
    let (fake, st) = Fake::new(&w);
    st.lock().unwrap().remove_fails = true;
    let p = execute(&mut ctx(&w, fake), "archive", "o/proj", true, None, None).unwrap();
    assert_eq!(
        step(&p, "search"),
        ("failed", "remove index proj: index busy")
    );
    assert_eq!(p.ok, Some(false));
    assert_eq!(step(&p, "directory").0, "planned");
    untouched(&w);

    // A palace holding a dangling link: the copy raises.
    let w = world();
    std::os::unix::fs::symlink(
        "/zz-missing-12287",
        format!("{}/palaces/o-proj/dangling", w.w),
    )
    .unwrap();
    let (fake, st) = Fake::new(&w);
    let p = execute(&mut ctx(&w, fake), "archive", "o/proj", true, None, None).unwrap();
    let (status, detail) = step(&p, "memory");
    assert_eq!(status, "failed");
    assert!(detail.starts_with("Error: ["), "{detail}");
    assert!(
        st.lock().unwrap().removed.is_empty(),
        "an index was removed after a failed copy"
    );
    untouched(&w);
}

/// Ports whose every registry read panics.
struct Panics;

impl Ports for Panics {
    fn registered(&self) -> Result<Vec<Row>, LifecycleError> {
        panic!("boom")
    }
    fn record_config_dir(&self, _: &str) -> Result<Option<String>, LifecycleError> {
        Ok(None)
    }
    fn tmux_paths(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn tm_sessions(&self) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
    fn git(&self, _: &str, _: &[&str]) -> Result<Ran, LifecycleError> {
        Err(LifecycleError::new("OSError", "no git"))
    }
    fn git_net(&self, _: &str, _: &[&str], _: Option<&str>) -> Result<Ran, LifecycleError> {
        Err(LifecycleError::new("OSError", "no git"))
    }
    fn gh_config_dir(&self, _: Option<&str>, _: Option<&str>) -> Option<String> {
        None
    }
    fn gh_reach(&self, _: &str, _: &str) -> Result<(bool, String), LifecycleError> {
        Ok((false, String::new()))
    }
    fn search_indexes(&self) -> Result<Vec<Index>, String> {
        Ok(Vec::new())
    }
    fn search_remove(&self, _: &str) -> Result<(bool, String), LifecycleError> {
        Ok((false, String::new()))
    }
    fn pinned_palace(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn palace_dirs(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn palace_data_dir(&self, _: &str) -> Option<String> {
        None
    }
    fn palace_vectors(&self, _: &str) -> Option<i64> {
        None
    }
    fn memory_version(&self) -> Option<String> {
        None
    }
    fn palace_compact_measure(&self, _: &str) -> (bool, String) {
        (false, String::new())
    }
    fn now(&self) -> f64 {
        0.0
    }
}

/// Why: the script's `except Exception` marks the job failed; a panic must
/// not leave a job "running" forever and block every later run.
/// What: the run's thread panics; the job is `failed` with an internal refusal.
/// Test: this test.
#[test]
fn a_panicking_run_is_a_failed_job() {
    let factory: CtxFactory =
        Arc::new(|| Ctx::new(Box::new(Panics), "/a", "/m", "/nonexistent/s.json", "/l"));
    let (tx, rx) = mpsc::channel::<()>();
    let tx = Mutex::new(tx);
    let lc = Lifecycle::new(
        factory,
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    );
    let b = json!({"action": "archive", "project": "o/p", "token": "t"});
    lc.run(b.as_object().unwrap()).unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    let st = lc.status(b.as_object().unwrap()).unwrap();
    assert_eq!(st["state"], "failed");
    assert_eq!(
        st["plan"]["refusals"][0],
        json!({"code": "internal", "detail": "panic"})
    );
    assert_eq!(st["plan"]["ok"], false);
}

/// Why: #12287, a panic in the context factory after the job is marked
/// `running` left it running, and every later run answered 409.
/// What: the first factory call panics; the panic propagates, the job is
/// `failed`, and the next run starts.
/// Test: this test.
#[test]
fn a_panicking_factory_leaves_no_running_job() {
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let f = Arc::clone(&first);
    let factory: CtxFactory = Arc::new(move || {
        if f.swap(false, std::sync::atomic::Ordering::SeqCst) {
            panic!("factory");
        }
        Ctx::new(Box::new(Panics), "/a", "/m", "/nonexistent/s.json", "/l")
    });
    let (tx, rx) = mpsc::channel::<()>();
    let tx = Mutex::new(tx);
    let lc = Lifecycle::new(
        factory,
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    );
    let b = json!({"action": "archive", "project": "o/p", "token": "t"});
    let b = b.as_object().unwrap();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lc.run(b)));
    assert!(r.is_err(), "the factory panic did not propagate");
    let st = lc.status(b).unwrap();
    assert_eq!(st["state"], "failed");
    assert_eq!(
        st["plan"]["refusals"][0],
        json!({"code": "internal", "detail": "panic"})
    );
    assert_eq!(lc.run(b).unwrap(), json!({"state": "running"}));
    rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    assert_eq!(lc.status(b).unwrap()["state"], "failed");
}

/// Why: #12287 departure 6, a non-string `confirm` raised in the script.
/// What: a decommission run whose `confirm` is a number is no typed name:
/// the job fails with `name-not-confirmed` and nothing moves.
/// Test: this test.
#[test]
fn a_non_text_confirm_is_no_typed_name() {
    let w = Arc::new(world());
    let (_, st) = Fake::new(&w);
    let factory: CtxFactory = {
        let (w, st) = (Arc::clone(&w), Arc::clone(&st));
        Arc::new(move || ctx(&w, Fake::sharing(&w, &st)))
    };
    let token = execute(&mut factory(), "decommission", "o/proj", false, None, None)
        .unwrap()
        .token
        .unwrap();
    let (tx, rx) = mpsc::channel::<()>();
    let tx = Mutex::new(tx);
    let lc = Lifecycle::new(
        factory,
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
    );
    let b = json!({"action": "decommission", "project": "o/proj", "token": token, "confirm": 5});
    let b = b.as_object().unwrap();
    assert_eq!(lc.run(b).unwrap(), json!({"state": "running"}));
    rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    let s = lc.status(b).unwrap();
    assert_eq!(s["state"], "failed");
    assert_eq!(s["plan"]["ok"], false);
    assert_eq!(s["plan"]["refusals"][0]["code"], "name-not-confirmed");
    assert!(st.lock().unwrap().calls.iter().all(|c| c[0] != "push"));
    untouched(&w);
}

/// Why: an exception in a route answers 500 and names only its type.
/// What: a restore over a malformed state file raises in `plan`.
/// Test: this test.
#[test]
fn an_internal_error_is_a_500_naming_only_the_type() {
    let t = tempfile::tempdir().unwrap();
    let state = t.path().join("s.json").to_string_lossy().into_owned();
    std::fs::write(&state, "{").unwrap();
    let s2 = state.clone();
    let factory: CtxFactory = Arc::new(move || Ctx::new(Box::new(Panics), "/a", "/m", &s2, "/l"));
    let lc = Lifecycle::new(factory, Arc::new(|| {}));
    let body = br#"{"action": "restore", "project": "o/p"}"#;
    let r = handle("architect", &["plan"], |_| None, body, "c", &lc);
    assert_eq!(
        (r.status, r.body.clone()),
        (500, json!({"error": "internal error", "code": "internal"}))
    );
    assert_eq!(
        r.log.as_deref(),
        Some("dashboard-serve: projects route plan failed (JSONDecodeError)\n")
    );
    let r = handle(
        "architect",
        &["plan"],
        |_| Some((403, "permission_denied".into(), "nope".into())),
        body,
        "c",
        &lc,
    );
    assert_eq!(r.status, 403);
}

/// Why: the shipped binary must not act outside an Architect checkout.
/// What: from a directory with no `ARCHITECT.md` above it, exit 1 and say so.
/// Test: this test.
#[test]
fn shipped_project_lifecycle_without_a_checkout_exits_1() {
    let t = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-project-lifecycle"))
        .args(["archive", "o/p"])
        .current_dir(t.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no Architect checkout"), "{err}");
    assert!(out.stdout.is_empty());
}
