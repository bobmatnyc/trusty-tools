//! The add port's error arms and seams (#12029 P2i): the kept fail-open and
//! mislabelled branches (rulings Q5, Q6), the shared lock and writer class
//! (AC2), the body checks (AC4) and the live `datg` on `PATH`.

use std::cell::RefCell;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::cases::Scripted;

// #12153: the crate's one stub writer, shared with the integration tests.
#[path = "../../../tests/exec_stub/mod.rs"]
mod exec_stub;
use super::item::new_item;
use super::ledger::{DashDb, InProcessDb, Ledger, PathDatg, Ran};
use super::{Add, Reply, int_field, post, text_field};
use crate::clock::FakeClock;
use crate::dashboard::store::py::{PyStore, TEST_LOCK_WAIT};
use crate::dashboard::store::writer::{WriterClass, claims};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::get;

type R = Result<(), Box<dyn std::error::Error>>;

const NOW: f64 = 1_795_784_400.0;

const STATE: &str = r#"{"goals": [{"id": "tt-G01", "title": "Ship", "rank": 1, "maps": "G01"}],
 "tasks": [{"id": "tt-T01", "goal": "tt-G01", "title": "Write docs", "status": "open", "done_when": "README updated"}]}"#;

fn v(text: &str) -> PyValue {
    match loads(text) {
        Ok(v) => v,
        Err(e) => panic!("bad test JSON: {}", e.py_str()),
    }
}

fn task_body() -> PyValue {
    v(r#"{"kind": "task", "title": "Write docs", "done_when": "README updated", "by": "page"}"#)
}

/// A dir store under `<tmp>/q` with one active goal and one session.
fn store(tmp: &Path) -> PyStore {
    let st = PyStore::for_test(&tmp.join("q"), "dir");
    for (coll, id, body) in [
        (
            "goals",
            "G01",
            r#"{"kind": "directed", "title": "Ship", "lifecycle": "active", "rank": 1}"#,
        ),
        (
            "goals",
            "G02",
            r#"{"kind": "directed", "title": "Grow", "lifecycle": "active", "rank": 5}"#,
        ),
        ("sessions", "S01", r#"{"name": "pm-alpha"}"#),
    ] {
        if let Err(e) = st.set_json(coll, id, body) {
            panic!("seed {coll}/{id}: {e}");
        }
    }
    st
}

/// The ledger answers `add T` with `tt-T01`, then each of `more`.
fn ledger(more: &[&str]) -> Scripted {
    let mut answers = vec![v(r#"{"rc": 0, "stdout": "tt-T01\n"}"#)];
    answers.extend(more.iter().map(|a| v(a)));
    Scripted::new(answers)
}

fn show() -> String {
    format!(r#"{{"rc": 0, "state": {STATE}}}"#)
}

fn no_env(_: &str) -> Option<String> {
    None
}

/// Runs `post` on `body` with the in-process `dashboard-db` unless `db` is given.
fn run(tmp: &Path, st: &PyStore, l: &dyn Ledger, db: Option<&dyn DashDb>, body: &PyValue) -> Reply {
    let clock = Arc::new(FakeClock::new(NOW));
    let live = InProcessDb {
        checkout: tmp.to_path_buf(),
        cwd: tmp.to_path_buf(),
        env: &no_env,
        clock: clock.clone(),
    };
    let a = Add {
        store: st,
        il: "il",
        ledger: l,
        db: db.unwrap_or(&live),
        clock: clock.as_ref(),
        stderr: RefCell::new(String::new()),
    };
    post(&a, body)
}

fn count(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |d| d.filter_map(Result::ok).count())
}

/// Q5: a failed `datg update --priority` is reported as a missing dashboard item.
#[test]
fn a_failed_priority_update_is_reported_as_a_missing_item() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let l = ledger(&[r#"{"rc": 2, "stderr": "datg: priority must be 1-5\n"}"#]);
    let mut body = task_body();
    body = crate::dashboard::pydb::set(&body, "priority", v("3"));
    let got = run(tmp.path(), &st, &l, None, &body);
    let want = "task tt-T01 is in the ledger but its dashboard item was not made \
                (priority must be 1-5); the next sync adds it";
    assert_eq!(got, Reply::Err(502, "write_failed", want.into()));
    assert_eq!(count(&tmp.path().join("q/items")), 0);
    assert_eq!(count(&tmp.path().join("q/il_steers")), 0);
    Ok(())
}

/// Q5: an error after `datg add` that is not an `AddError` escapes as 502
/// `nothing was added`, though the ledger task exists; a timeout too.
#[test]
fn a_state_read_after_the_add_escapes_as_nothing_was_added() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let cases = [
        (
            r#"{"rc": 2, "stderr": "datg: state.json missing; run init\n"}"#,
            "state.json missing; run init".to_owned(),
        ),
        (
            r#"{"raise": "timeout"}"#,
            "Command '['datg', '--project', 'il', 'show']' timed out after 60 seconds".to_owned(),
        ),
    ];
    for (answer, why) in cases {
        let l = ledger(&[answer]);
        let got = run(tmp.path(), &st, &l, None, &task_body());
        assert_eq!(
            got,
            Reply::Err(502, "write_failed", format!("nothing was added: {why}"))
        );
        assert!(
            l.lines.borrow()[0].contains("\"add\", \"T\""),
            "the ledger add ran"
        );
    }
    Ok(())
}

/// Q5: `_notify` runs outside the `try`, so its failure escapes the handler
/// after the item is written (here the other writer class owns `il_steers`).
#[test]
fn a_failed_notice_escapes_the_handler_after_the_item_is_written() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let rust = crate::dashboard::store::Store::new(
        tmp.path().join("q"),
        crate::dashboard::store::Format::Dir,
    )
    .with_secret_scan(|_| None)
    .with_writer_claim();
    rust.set(
        "il_steers",
        "N01",
        serde_json::json!({"status": "new"}),
        None,
    )?;
    let got = run(tmp.path(), &st, &ledger(&[&show()]), None, &task_body());
    assert!(
        matches!(&got, Reply::Uncaught(l) if l.starts_with("WriterClassError: ")),
        "{got:?}"
    );
    assert!(tmp.path().join("q/items/T01.json").exists());
    assert_eq!(
        count(&tmp.path().join("q/il_steers")),
        1,
        "only the other class's document"
    );
    Ok(())
}

/// A `dashboard-db` that succeeds with no output.
struct Silent;

impl DashDb for Silent {
    fn run(&self, _root: &str, _args: &[String]) -> Ran {
        Ran {
            rc: 0,
            stdout: String::new(),
            stderr: String::new(),
        }
    }
}

/// Q5: a create that prints no id answers 201 with `dash ""`; the goal form
/// then maps the ledger goal to `""`.
#[test]
fn an_id_less_create_answers_201_with_an_empty_dash() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let got = run(
        tmp.path(),
        &st,
        &ledger(&[&show()]),
        Some(&Silent),
        &task_body(),
    );
    let want = v(r#"{"ok": true, "kind": "task", "id": "tt-T01", "dash": ""}"#);
    assert_eq!(got, Reply::Sent(201, want));
    let l = Scripted::new(vec![
        v(r#"{"rc": 0, "stdout": "tt-G03\n"}"#),
        v(r#"{"rc": 0}"#),
    ]);
    let body = v(r#"{"kind": "goal", "title": "Grow", "finish": "more users"}"#);
    let got = run(tmp.path(), &st, &l, Some(&Silent), &body);
    assert!(matches!(&got, Reply::Sent(201, _)), "{got:?}");
    let last = l.lines.borrow().last().cloned().unwrap_or_default();
    assert_eq!(
        last,
        r#"datg ["--project", "il", "update", "tt-G03", "--maps", ""]"#
    );
    Ok(())
}

/// Q5: `by` is checked outside the handler's `try`; an over-long one escapes before any ledger call.
#[test]
fn an_over_long_by_escapes_the_handler() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let l = ledger(&[]);
    let body = crate::dashboard::pydb::set(&task_body(), "by", PyValue::Str("b".repeat(81)));
    let got = run(tmp.path(), &st, &l, None, &body);
    assert_eq!(
        got,
        Reply::Uncaught("AddError: by is over 80 characters".into())
    );
    assert!(l.lines.borrow().is_empty());
    Ok(())
}

/// Q5: a successful `datg add` with blank stdout is the script's `IndexError`.
#[test]
fn empty_datg_stdout_is_an_index_error() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let l = Scripted::new(vec![v(r#"{"rc": 0, "stdout": " \n"}"#)]);
    let got = run(tmp.path(), &st, &l, None, &task_body());
    assert_eq!(
        got,
        Reply::Uncaught("IndexError: list index out of range".into())
    );
    Ok(())
}

/// Q6: with no rank the dashboard goal takes the largest dashboard rank + 1,
/// whatever rank the ledger gives its own goal; a taken rank is refused.
#[test]
fn goal_rank_defaults_to_the_dashboard_max_plus_one() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let l = Scripted::new(vec![
        v(r#"{"rc": 0, "stdout": "tt-G03\n"}"#),
        v(r#"{"rc": 0}"#),
    ]);
    let body = v(r#"{"kind": "goal", "title": "Grow", "finish": "more users"}"#);
    let got = run(tmp.path(), &st, &l, None, &body);
    assert!(matches!(&got, Reply::Sent(201, _)), "{got:?}");
    assert!(!l.lines.borrow()[0].contains("--rank"));
    let doc = st.get(&v(r#""goals""#), &v(r#""G03""#))?;
    assert_eq!(get(&doc.data, "rank"), Some(&v("6")));
    let taken = crate::dashboard::pydb::set(&body, "rank", v("5"));
    let got = run(tmp.path(), &st, &Scripted::new(vec![]), None, &taken);
    let want = "rank 5 is already taken; leave it empty to add the goal last";
    assert_eq!(got, Reply::Err(400, "bad_request", want.into()));
    Ok(())
}

/// A test-held `flock` (`mode`) on `<store>/.lock`, kept until the guard
/// drops; #12183: the guard's `LOCK_UN` frees it even if a child has the fd.
fn held_lock(store: &Path, mode: libc::c_int) -> std::io::Result<crate::ledger::store::FlockGuard> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(store.join(".lock"))?;
    // SAFETY: the fd stays open for `file`'s life; flock touches nothing else.
    if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(crate::ledger::store::FlockGuard::locked(file))
}

/// AC2: the item, goal and notice writes wait on the store's shared `flock`
/// and claim their collections for the Python writer class.
#[test]
fn add_writes_take_the_shared_store_lock() -> R {
    let tmp = tempfile::tempdir()?;
    drop(store(tmp.path()));
    let q = tmp.path().join("q");
    // #12183: no fixed sleep. A shared hold lets the add read and blocks only
    // its writes; a short wait makes the refusal the observable end.
    let shared = held_lock(&q, libc::LOCK_SH)?;
    let short = Duration::from_millis(50);
    let st = PyStore::for_test(&q, "dir").with_lock_wait(short);
    TEST_LOCK_WAIT.with(|w| w.set(Some(short)));
    let refused = run(tmp.path(), &st, &ledger(&[&show()]), None, &task_body());
    TEST_LOCK_WAIT.with(|w| w.set(None));
    assert!(
        matches!(&refused, Reply::Err(_, _, m) if m.contains("held")),
        "{refused:?}"
    );
    assert!(
        !q.join("items/T01.json").exists(),
        "written while the lock was held"
    );
    drop(shared);
    // An exclusive hold: the add completes once the lock is released.
    let held = held_lock(&q, libc::LOCK_EX)?;
    let root = tmp.path().to_path_buf();
    let worker = std::thread::spawn(move || {
        let st = PyStore::for_test(&root.join("q"), "dir");
        run(&root, &st, &ledger(&[&show()]), None, &task_body())
    });
    drop(held);
    let got = worker.join().map_err(|_| "the add panicked")?;
    assert!(matches!(&got, Reply::Sent(201, _)), "{got:?}");
    let owned = claims(&q)?;
    for coll in ["items", "il_steers", "goals"] {
        assert_eq!(owned.get(coll), Some(&WriterClass::Python), "{coll}");
    }
    Ok(())
}

/// AC2: a store whose `items` the Rust writer class owns refuses the item;
/// the add reports it and writes neither the item nor the notice.
#[test]
fn a_store_claimed_by_the_rust_writer_refuses_with_nothing_written() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let rust = crate::dashboard::store::Store::new(
        tmp.path().join("q"),
        crate::dashboard::store::Format::Dir,
    )
    .with_secret_scan(|_| None)
    .with_writer_claim();
    rust.set("items", "B01", serde_json::json!({"kind": "blocker"}), None)?;
    let got = run(tmp.path(), &st, &ledger(&[&show()]), None, &task_body());
    let Reply::Err(502, "write_failed", msg) = &got else {
        panic!("{got:?}");
    };
    assert!(msg.starts_with("task tt-T01 is in the ledger but its dashboard item was not made (dashboard write failed: WriterClassError: "), "{msg}");
    assert!(!tmp.path().join("q/items/T01.json").exists());
    assert_eq!(count(&tmp.path().join("q/il_steers")), 0);
    Ok(())
}

/// AC4: lengths in code points after a Unicode strip; bool and float refused; `""` and null absent.
#[test]
fn text_and_int_checks_match_python() {
    let b = |t: &str| v(t);
    assert_eq!(
        text_field(&b(r#"{"t": "　 x  "}"#), "t", true, 1).map_err(|e| e.msg),
        Ok("x".into())
    );
    let long = PyValue::Dict(vec![("t".into(), PyValue::Str("\u{e9}".repeat(160)))]);
    assert!(text_field(&long, "t", true, 160).is_ok());
    let over = PyValue::Dict(vec![(
        "done_when".into(),
        PyValue::Str("\u{e9}".repeat(301)),
    )]);
    assert_eq!(
        text_field(&over, "done_when", true, 300).map_err(|e| e.msg),
        Err("done when is over 300 characters".into())
    );
    assert_eq!(
        text_field(&b(r#"{"t": 5}"#), "t", false, 3).map_err(|e| e.msg),
        Ok(String::new())
    );
    for absent in [r#"{}"#, r#"{"k": null}"#, r#"{"k": ""}"#] {
        assert_eq!(int_field(&b(absent), "k", 1, 5), Ok(None), "{absent}");
    }
    for bad in [
        r#"{"k": true}"#,
        r#"{"k": false}"#,
        r#"{"k": 2.0}"#,
        r#"{"k": "2"}"#,
        r#"{"k": 0}"#,
        r#"{"k": 6}"#,
    ] {
        assert!(int_field(&b(bad), "k", 1, 5).is_err(), "{bad}");
    }
    assert_eq!(int_field(&b(r#"{"k": 5}"#), "k", 1, 5), Ok(Some(5)));
}

/// A parked overflow task's item is created parked, with the page's park form.
#[test]
fn new_item_parks_an_overflow_task_with_the_park_form() {
    let t = v(
        r#"{"id": "tt-T05", "goal": "tt-G01", "title": "Later", "status": "parked", "overflow": true}"#,
    );
    let mut warn = String::new();
    let doc = new_item(&t, "tt-", None, "2026-11-28T09:00:00Z", &mut warn).unwrap_or(PyValue::Null);
    assert_eq!(get(&doc, "status"), Some(&v(r#""open""#)));
    let parked = v(
        r#"{"until": null, "choice": "indefinite", "reason": "overflow", "at": "2026-11-28T09:00:00Z", "by": "architect"}"#,
    );
    assert_eq!(get(&doc, "parked"), Some(&parked));
    assert_eq!(get(&doc, "goal"), Some(&v(r#""G01""#)));
    assert!(warn.is_empty());
}

/// The live ledger is `datg` found on `PATH` (ruling Q2): the add's calls
/// reach a stub there, a snooze's ops reach its stdin, and with no `datg`
/// on `PATH` the add is 502 `nothing was added`.
#[test]
fn datg_runs_from_path_end_to_end() -> R {
    let tmp = tempfile::tempdir()?;
    let st = store(tmp.path());
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin)?;
    let state = r#"{"goals": [], "tasks": [{"id": "tt-T01", "goal": "tt-G09", "maps": "G01", "title": "Write docs",
      "status": "open", "done_when": "README updated",
      "reminders": [{"n": 1, "at": "2026-11-28T09:00Z", "note": "call", "state": "fired", "every": null}]}]}"#;
    std::fs::write(bin.join("state.json"), state)?;
    let stub = "#!/bin/sh\nd=${0%/*}\necho \"$*\" >> \"$d/calls.log\"\ncase \"$3\" in\n  add) echo tt-T01 ;;\n  show) /bin/cat \"$d/state.json\" ;;\n  batch) /bin/cat > \"$d/batch.json\" ;;\n  *) echo ok ;;\nesac\n";
    // #12153: no write fd a sibling test's fork can inherit, so exec never ETXTBSYs.
    exec_stub::write_executable(&bin.join("datg"), stub)?;
    let live = PathDatg {
        path: Some(bin.to_string_lossy().into_owned()),
        cwd: tmp.path().to_path_buf(),
    };
    let got = run(tmp.path(), &st, &live, None, &task_body());
    assert!(matches!(&got, Reply::Sent(201, _)), "{got:?}");
    let calls = std::fs::read_to_string(bin.join("calls.log"))?;
    assert_eq!(
        calls,
        "--project il add T --title Write docs --done-when README updated\n--project il show\n"
    );
    let snooze = v(r#"{"id": "tt-T01", "n": 1, "action": "snooze", "minutes": 5}"#);
    let got = crate::dashboard::pyremind::post(&live, "il", &snooze, NOW);
    assert!(matches!(&got, Reply::Sent(200, _)), "{got:?}");
    let ops = std::fs::read_to_string(bin.join("batch.json"))?;
    assert!(
        ops.contains(r#""op": "remind_done""#) && ops.contains(r#""op": "remind""#),
        "{ops}"
    );
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty)?;
    let none = PathDatg {
        path: Some(empty.to_string_lossy().into_owned()),
        cwd: tmp.path().to_path_buf(),
    };
    let got = run(tmp.path(), &st, &none, None, &task_body());
    let want = "nothing was added: [Errno 2] No such file or directory: 'datg'";
    assert_eq!(got, Reply::Err(502, "write_failed", want.into()));
    Ok(())
}
