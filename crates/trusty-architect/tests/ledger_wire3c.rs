//! #12301 wire-3c: the Rust `morning_brief`, `dream`, `list_panes` and
//! `exited_step` ledger steps.
//!
//! Why: the four steps leave `fleet-poll-ledger.py` for the Rust
//! `FleetPoll`; each must raise the alerts, log the lines and move the
//! poll-state keys the `fleet-poll.py` wrapper does, and a failure must fail
//! the step without moving its state key.
//! What: each test builds a synthetic checkout (a dir-format dashboard store
//! under `local/owner-queue`) in a temp dir and runs the step through
//! `RustFleetPoll` and `ledger_run::run_steps`, with a scripted tmux and
//! fixed clocks. The expected values are the frozen wrappers' formats
//! (`fleet-poll.py` `morning_brief_alerts`, `dream_alerts`, `list_panes`,
//! `exit_reason`, `exited_step`).
//! Test: this file.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use trusty_architect::ctxwatch::cli::live_pid;
use trusty_architect::il::Json;
use trusty_architect::poller::steps::ledger_daily::DREAM_TEXT;
use trusty_architect::poller::steps::ledger_dash::DashDeps;
use trusty_architect::poller::steps::ledger_exited::{exit_reason, pane_rows};
use trusty_architect::poller::steps::ledger_fleet::{LedgerDeps, RustFleetPoll};
use trusty_architect::poller::steps::ledger_run::{Ran, run_steps};
use trusty_architect::{FakeClock, ScriptedTmux, Tmux};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// 2026-11-30T08:00:00Z, a Monday.
const MON_0800: f64 = 1_796_025_600.0;
/// 2026-11-30T06:00:00Z.
const MON_0600: f64 = 1_796_018_400.0;
/// 2026-11-30T06:31:00Z.
const MON_0631: f64 = 1_796_020_260.0;
/// 2026-11-30T09:15:00Z.
const MON_0915: f64 = 1_796_030_100.0;
/// 2026-12-01T08:00:00Z.
const TUE_0800: f64 = 1_796_112_000.0;

/// One store document at `<dir>/local/owner-queue/<coll>/<id>.json`.
fn put(dir: &Path, coll: &str, id: &str, body: &str) -> R {
    let d = dir.join("local/owner-queue").join(coll);
    fs::create_dir_all(&d)?;
    fs::write(d.join(format!("{id}.json")), body)?;
    Ok(())
}

fn read_doc(dir: &Path, coll: &str, id: &str) -> Result<Value, E> {
    let p = dir
        .join("local/owner-queue")
        .join(coll)
        .join(format!("{id}.json"));
    Ok(serde_json::from_str(&fs::read_to_string(p)?)?)
}

/// What one run of `steps` gave back.
struct Out {
    ran: Ran,
    written: Vec<String>,
}

/// Runs `steps` over the checkout at `dir`, environment `vars`, at `now`;
/// a shadow (dry) run when `dry`. `state` is the shim's poll-state subset.
fn run(
    dir: &Path,
    vars: &[(&str, &str)],
    tmux: Option<&dyn Tmux>,
    state: &mut Json,
    now: f64,
    dry: bool,
    steps: &[&str],
) -> Result<Out, E> {
    let owned: Vec<(String, String)> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let env = |k: &str| owned.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let clock = FakeClock::new(now);
    let deps = LedgerDeps {
        root: dir,
        env: &env,
        environ: &owned,
        clock: &clock,
        alive: &live_pid,
        home: Some(dir),
        datg: Vec::new(),
        archive: Vec::new(),
    };
    let dash = DashDeps {
        env: &env,
        cwd: dir.to_path_buf(),
        clock: Arc::new(FakeClock::new(now)),
    };
    let mut fp = RustFleetPoll::new(deps).with_dashboard(dash);
    if let Some(t) = tmux {
        fp = fp.with_tmux(t);
    }
    let shadow = dir.join("shadow").to_string_lossy().into_owned();
    let ran = run_steps(&mut fp, now, state, dry.then_some(shadow.as_str()), steps)?;
    Ok(Out {
        ran,
        written: fp.take_written(),
    })
}

fn obj(pairs: &[(&str, Json)]) -> Json {
    Json::Obj(
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}

fn st(s: &str) -> Json {
    Json::Str(s.to_owned())
}

fn field<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or("<missing>")
}

fn failed(ran: &Ran) -> Vec<&str> {
    ran.failures.iter().map(|(n, _)| n.as_str()).collect()
}

const UTC: [(&str, &str); 1] = [("TZ", "UTC")];

#[test]
fn morning_brief_fires_once_per_local_day_and_records_the_date() -> R {
    let tmp = tempfile::tempdir()?;
    let settings = r#"{"version": 1, "tz": "UTC", "morning_brief": {"time": "7:30"}}"#;
    put(tmp.path(), "meta", "settings", settings)?;
    let mut state = obj(&[]);
    let out = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        MON_0800,
        false,
        &["morning_brief"],
    )?;
    assert!(out.ran.failures.is_empty(), "{:?}", out.ran.failures);
    assert_eq!(out.ran.alerts.len(), 1);
    let a = &out.ran.alerts[0];
    assert_eq!(field(a, "kind"), "morning_brief");
    assert_eq!(field(a, "fingerprint"), "morning_brief|2026-11-30");
    let start = "2026-11-27T07:30:00Z";
    let end = "2026-11-30T08:00:00Z";
    assert_eq!(
        field(a, "detail"),
        format!("start={start} end={end} local=07:30 tz=UTC")
    );
    assert_eq!(
        field(a, "display"),
        format!("[dashboard]: morning brief due 2026-11-30 07:30 UTC; window {start} to {end}")
    );
    let keys: Vec<&str> = a.entries().iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys.last(), Some(&"window"), "window follows display");
    let window = obj(&[
        ("date", st("2026-11-30")),
        ("start", st(start)),
        ("end", st(end)),
        ("time", st("07:30")),
        ("tz", st("UTC")),
    ]);
    assert_eq!(a.get("window"), Some(&window));
    assert_eq!(
        out.written,
        ["morning brief settings: time '7:30' is not HH:MM; default 07:30 used"]
    );
    let fired = obj(&[("morning_brief", obj(&[("last", st("2026-11-30"))]))]);
    assert_eq!(state, fired);
    // The same day again: no alert, no warning line, the date kept.
    let again = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        MON_0915,
        false,
        &["morning_brief"],
    )?;
    assert!(again.ran.alerts.is_empty() && again.written.is_empty());
    assert_eq!(state, fired);
    Ok(())
}

/// Fail-Open check: a store that cannot open fails the step and leaves the mark.
#[test]
fn morning_brief_store_error_logs_and_leaves_state() -> R {
    let tmp = tempfile::tempdir()?;
    let mut state = obj(&[("morning_brief", obj(&[("last", st("2026-11-27"))]))]);
    let before = state.clone();
    let vars = [("TZ", "UTC"), ("DASHBOARD_FORMAT", "bogus")];
    let out = run(
        tmp.path(),
        &vars,
        None,
        &mut state,
        MON_0800,
        false,
        &["morning_brief"],
    )?;
    assert!(out.ran.alerts.is_empty());
    assert_eq!(failed(&out.ran), ["morning_brief"]);
    assert_eq!(out.written.len(), 1, "{:?}", out.written);
    assert!(
        out.written[0].starts_with("morning brief ERROR "),
        "{:?}",
        out.written
    );
    assert_eq!(state, before);
    Ok(())
}

/// The script's `mark.get` on a non-dict raises `AttributeError`; the port
/// fails the step the same way instead of resetting the mark. Before the
/// window the step returns before `mark.get`, so it does not fail.
#[test]
fn morning_brief_non_object_mark_fails_loud() -> R {
    let tmp = tempfile::tempdir()?;
    put(
        tmp.path(),
        "meta",
        "settings",
        r#"{"version": 1, "tz": "UTC"}"#,
    )?;
    let mut state = obj(&[("morning_brief", st("2026-11-27"))]);
    let before = state.clone();
    // #12301: 06:00 is before the 07:30 brief; the mark is never read.
    let early = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        MON_0600,
        false,
        &["morning_brief"],
    )?;
    assert!(early.ran.alerts.is_empty());
    assert!(early.ran.failures.is_empty(), "{:?}", early.ran.failures);
    assert!(early.written.is_empty(), "{:?}", early.written);
    assert_eq!(state, before);
    let out = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        MON_0800,
        false,
        &["morning_brief"],
    )?;
    assert!(out.ran.alerts.is_empty());
    assert_eq!(failed(&out.ran), ["morning_brief"]);
    assert_eq!(
        out.written,
        ["morning brief ERROR AttributeError: 'str' object has no attribute 'get'"]
    );
    assert_eq!(state, before);
    Ok(())
}

#[test]
fn dream_fires_after_six_thirty_once_per_day() -> R {
    let tmp = tempfile::tempdir()?;
    // No settings document: `{}`, the zone from `TZ`.
    let mut state = obj(&[]);
    let early = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        MON_0600,
        false,
        &["dream"],
    )?;
    assert!(early.ran.alerts.is_empty() && early.ran.failures.is_empty());
    assert_eq!(state, obj(&[]), "before 06:30 the mark is not even created");
    let out = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        MON_0631,
        true,
        &["dream"],
    )?;
    assert!(out.ran.failures.is_empty(), "{:?}", out.ran.failures);
    assert_eq!(out.ran.alerts.len(), 1);
    let a = &out.ran.alerts[0];
    assert_eq!(field(a, "kind"), "dream");
    assert_eq!(field(a, "fingerprint"), "dream|2026-11-30");
    let detail: String = format!("{DREAM_TEXT}; local=06:30 tz=UTC")
        .chars()
        .take(trusty_architect::classify::alerts::DETAIL_MAX)
        .collect();
    assert_eq!(field(a, "detail"), detail);
    assert_eq!(
        field(a, "display"),
        format!("[dashboard]: dream pass due 2026-11-30: {DREAM_TEXT}")
    );
    let fired = obj(&[("dream", obj(&[("last", st("2026-11-30"))]))]);
    assert_eq!(
        state, fired,
        "a shadow run moves the mark too, as the script does"
    );
    let again = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        MON_0915,
        false,
        &["dream"],
    )?;
    assert!(again.ran.alerts.is_empty());
    let next = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        TUE_0800,
        false,
        &["dream"],
    )?;
    assert_eq!(next.ran.alerts.len(), 1);
    assert_eq!(state, obj(&[("dream", obj(&[("last", st("2026-12-01"))]))]));
    Ok(())
}

/// Fail-Open check: an unreadable settings document fails the step and leaves the mark.
#[test]
fn dream_store_error_logs_and_leaves_state() -> R {
    let tmp = tempfile::tempdir()?;
    put(tmp.path(), "meta", "settings", "{not json")?;
    let mut state = obj(&[("dream", obj(&[("last", st("2026-11-29"))]))]);
    let before = state.clone();
    let out = run(
        tmp.path(),
        &UTC,
        None,
        &mut state,
        MON_0631,
        false,
        &["dream"],
    )?;
    assert!(out.ran.alerts.is_empty());
    assert_eq!(failed(&out.ran), ["dream"]);
    assert!(
        out.written[0].starts_with("dream ERROR "),
        "{:?}",
        out.written
    );
    assert_eq!(state, before);
    Ok(())
}

/// The `list-panes` rows of the exited fixtures.
const PANES: &str = "tm-beta\t%2\tzsh\t11\t/tmp\t0\n\
tm-gamma\t%3\tclaude\t11\t/tmp\t0\n\
tm-epsilon\t%4\tclaude\t11\t/tmp\t0\n";

/// Seven session records: two exited, one up, one up after an exit, one
/// parked, one the Architect's own, one a test fixture, one not a `tm-` name.
fn sessions(dir: &Path) -> R {
    let rec = |name: &str, state: &str| {
        format!(r#"{{"version": 1, "name": "{name}", "state": "{state}", "status": "Working"}}"#)
    };
    put(dir, "sessions", "S1", &rec("tm-alpha", "busy"))?;
    put(dir, "sessions", "S2", &rec("tm-beta", "idle"))?;
    put(dir, "sessions", "S3", &rec("tm-gamma", "busy"))?;
    put(dir, "sessions", "S4", &rec("tm-delta", "parked"))?;
    put(dir, "sessions", "S5", &rec("tm-architect", "busy"))?;
    put(dir, "sessions", "S6", &rec("tm-xtest-1", "busy"))?;
    put(dir, "sessions", "S7", &rec("other", "busy"))?;
    put(dir, "sessions", "S8", &rec("tm-epsilon", "exited"))?;
    Ok(())
}

#[test]
fn exited_step_marks_writes_and_alerts_live() -> R {
    let tmp = tempfile::tempdir()?;
    sessions(tmp.path())?;
    let tmux = ScriptedTmux::new().fallback("list-panes", PANES);
    let mut state = obj(&[]);
    let out = run(
        tmp.path(),
        &[],
        Some(&tmux),
        &mut state,
        MON_0800,
        false,
        &["exited_step"],
    )?;
    assert!(out.ran.failures.is_empty(), "{:?}", out.written);
    let at = "2026-11-30T08:00:00Z";
    let fps: Vec<&str> = out
        .ran
        .alerts
        .iter()
        .map(|a| field(a, "fingerprint"))
        .collect();
    assert_eq!(fps, [format!("S1@{at}"), format!("S2@{at}")]);
    assert_eq!(
        field(&out.ran.alerts[0], "detail"),
        "tm-alpha exited: tmux session gone"
    );
    assert_eq!(
        field(&out.ran.alerts[1], "display"),
        "[fleet] tm-beta exited: pane runs zsh, not Claude (detected 08:00Z)"
    );
    assert_eq!(field(&out.ran.alerts[0], "kind"), "session_exited");
    let s1 = read_doc(tmp.path(), "sessions", "S1")?;
    assert_eq!(s1["state"], "exited");
    assert_eq!(s1["status"], "Exited: tmux session gone (detected 08:00Z)");
    assert_eq!(s1["updated"], at);
    for (id, unchanged) in [
        ("S3", "busy"),
        ("S4", "parked"),
        ("S5", "busy"),
        ("S6", "busy"),
    ] {
        assert_eq!(
            read_doc(tmp.path(), "sessions", id)?["state"],
            unchanged,
            "{id}"
        );
    }
    let marked = obj(&[
        ("tm-alpha", obj(&[("at", st(at))])),
        ("tm-beta", obj(&[("at", st(at))])),
    ]);
    assert_eq!(state.get("exited"), Some(&marked));
    // A later cycle keeps the detected time: same fingerprint, no rewrite.
    let version = read_doc(tmp.path(), "sessions", "S1")?["version"].clone();
    let later = run(
        tmp.path(),
        &[],
        Some(&tmux),
        &mut state,
        MON_0915,
        false,
        &["exited_step"],
    )?;
    let fps: Vec<&str> = later
        .ran
        .alerts
        .iter()
        .map(|a| field(a, "fingerprint"))
        .collect();
    assert_eq!(fps, [format!("S1@{at}"), format!("S2@{at}")]);
    assert_eq!(read_doc(tmp.path(), "sessions", "S1")?["version"], version);
    Ok(())
}

#[test]
fn exited_step_recovers_a_session_running_again() -> R {
    let tmp = tempfile::tempdir()?;
    sessions(tmp.path())?;
    let tmux = ScriptedTmux::new().fallback("list-panes", PANES);
    let mut state = obj(&[(
        "exited",
        obj(&[("tm-epsilon", obj(&[("at", st("2026-11-29T01:00:00Z"))]))]),
    )]);
    let out = run(
        tmp.path(),
        &[],
        Some(&tmux),
        &mut state,
        MON_0800,
        false,
        &["exited_step"],
    )?;
    assert!(out.ran.failures.is_empty(), "{:?}", out.written);
    let s8 = read_doc(tmp.path(), "sessions", "S8")?;
    assert_eq!(s8["state"], "idle");
    assert_eq!(s8["status"], "Running again (detected 08:00Z)");
    let exited = state.get("exited").ok_or("no exited key")?;
    assert!(exited.get("tm-epsilon").is_none(), "the exit is forgotten");
    Ok(())
}

#[test]
fn exited_step_dry_run_alerts_without_writing() -> R {
    let tmp = tempfile::tempdir()?;
    sessions(tmp.path())?;
    let before = read_doc(tmp.path(), "sessions", "S1")?;
    let s8 = read_doc(tmp.path(), "sessions", "S8")?;
    let tmux = ScriptedTmux::new().fallback("list-panes", PANES);
    let mut state = obj(&[]);
    let out = run(
        tmp.path(),
        &[],
        Some(&tmux),
        &mut state,
        MON_0800,
        true,
        &["exited_step"],
    )?;
    assert!(out.ran.failures.is_empty(), "{:?}", out.written);
    assert_eq!(out.ran.alerts.len(), 2);
    assert_eq!(read_doc(tmp.path(), "sessions", "S1")?, before);
    assert_eq!(read_doc(tmp.path(), "sessions", "S8")?, s8);
    assert!(
        state.get("exited").is_some(),
        "the script sets the key in a dry run too"
    );
    Ok(())
}

/// Fail-Open check: a store that cannot open fails the step; `state["exited"]` stays.
#[test]
fn exited_step_store_error_logs_and_leaves_state() -> R {
    let tmp = tempfile::tempdir()?;
    sessions(tmp.path())?;
    let tmux = ScriptedTmux::new().fallback("list-panes", PANES);
    let mut state = obj(&[(
        "exited",
        obj(&[("tm-alpha", obj(&[("at", st("2026-11-29T01:00:00Z"))]))]),
    )]);
    let before = state.clone();
    let vars = [("DASHBOARD_FORMAT", "bogus")];
    let out = run(
        tmp.path(),
        &vars,
        Some(&tmux),
        &mut state,
        MON_0800,
        false,
        &["exited_step"],
    )?;
    assert!(out.ran.alerts.is_empty());
    assert_eq!(failed(&out.ran), ["exited_step"]);
    assert!(
        out.written[0].starts_with("exited step ERROR "),
        "{:?}",
        out.written
    );
    assert_eq!(state, before);
    Ok(())
}

/// Fail-Open check: a record that cannot be written is its own ERROR line;
/// the step fails but goes on, keeps the detected time, and the next cycle
/// writes the record with that same time.
#[test]
fn exited_step_write_error_fails_the_step_and_retries_with_the_same_at() -> R {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir()?;
    sessions(tmp.path())?;
    let tmux = ScriptedTmux::new().fallback("list-panes", PANES);
    let dir = tmp.path().join("local/owner-queue/sessions");
    // #12301: no temp file can be made beside the records, so every update fails.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555))?;
    let mut state = obj(&[]);
    let out = run(
        tmp.path(),
        &[],
        Some(&tmux),
        &mut state,
        MON_0800,
        false,
        &["exited_step"],
    );
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
    let out = out?;
    assert_eq!(failed(&out.ran), ["exited_step"]);
    assert!(
        out.written[0].starts_with("exited step write S1 ERROR "),
        "{:?}",
        out.written
    );
    assert!(
        out.written
            .iter()
            .any(|l| l.starts_with("exited step recover S8 ERROR ")),
        "{:?}",
        out.written
    );
    assert_eq!(out.ran.alerts.len(), 2, "the step goes on and alerts");
    assert_eq!(read_doc(tmp.path(), "sessions", "S1")?["state"], "busy");
    assert_eq!(read_doc(tmp.path(), "sessions", "S8")?["state"], "exited");
    let at = "2026-11-30T08:00:00Z";
    let marked = obj(&[
        ("tm-alpha", obj(&[("at", st(at))])),
        ("tm-beta", obj(&[("at", st(at))])),
    ]);
    assert_eq!(state.get("exited"), Some(&marked));
    // The fault cleared: the next cycle writes both records, the time kept.
    let again = run(
        tmp.path(),
        &[],
        Some(&tmux),
        &mut state,
        MON_0915,
        false,
        &["exited_step"],
    )?;
    assert!(again.ran.failures.is_empty(), "{:?}", again.written);
    let fps: Vec<&str> = again
        .ran
        .alerts
        .iter()
        .map(|a| field(a, "fingerprint"))
        .collect();
    assert_eq!(fps, [format!("S1@{at}"), format!("S2@{at}")]);
    let s1 = read_doc(tmp.path(), "sessions", "S1")?;
    assert_eq!(s1["state"], "exited");
    assert_eq!(s1["status"], "Exited: tmux session gone (detected 08:00Z)");
    let s8 = read_doc(tmp.path(), "sessions", "S8")?;
    assert_eq!(s8["state"], "idle");
    assert_eq!(s8["status"], "Running again (detected 09:15Z)");
    assert_eq!(state.get("exited"), Some(&marked));
    Ok(())
}

#[test]
fn exited_step_refuses_a_clock_before_2020() -> R {
    let tmp = tempfile::tempdir()?;
    sessions(tmp.path())?;
    let tmux = ScriptedTmux::new().fallback("list-panes", "");
    let mut state = obj(&[]);
    let out = run(
        tmp.path(),
        &[],
        Some(&tmux),
        &mut state,
        1_000_000.0,
        false,
        &["exited_step"],
    )?;
    assert!(out.ran.alerts.is_empty());
    assert_eq!(failed(&out.ran), ["exited_step"]);
    assert_eq!(
        out.written,
        ["exited step ERROR now=1000000.0 is before 2020; refusing to write"]
    );
    assert_eq!(state, obj(&[]));
    assert_eq!(read_doc(tmp.path(), "sessions", "S1")?["state"], "busy");
    Ok(())
}

/// Fail-Open check: `list_panes` raising fails `exited_step` before it runs.
#[test]
fn list_panes_failure_fails_the_step_and_leaves_state() -> R {
    let tmp = tempfile::tempdir()?;
    sessions(tmp.path())?;
    let tmux = ScriptedTmux::new().fail("list-panes", "no server running");
    let mut state = obj(&[("exited", obj(&[]))]);
    let out = run(
        tmp.path(),
        &[],
        Some(&tmux),
        &mut state,
        MON_0800,
        false,
        &["exited_step"],
    )?;
    assert!(out.ran.alerts.is_empty());
    assert_eq!(failed(&out.ran), ["exited_step"]);
    assert_eq!(
        out.written,
        ["exited_step ERROR TmuxError: list-panes: no server running"]
    );
    assert_eq!(state, obj(&[("exited", obj(&[]))]));
    assert_eq!(read_doc(tmp.path(), "sessions", "S1")?["state"], "busy");
    Ok(())
}

#[test]
fn list_panes_pads_short_rows_and_keeps_any_pane_field() -> R {
    let tmux = ScriptedTmux::new().script(
        "list-panes",
        "tm-a\t%1\tclaude\t11\t/w\t0\ntm-b\tx\tzsh\t10\n\n",
    );
    let rows = pane_rows(&tmux)?;
    let row = |s: &str, p: &str, c: &str, a: &str, path: &str, d: &str| {
        obj(&[
            ("session", st(s)),
            ("pane", st(p)),
            ("cmd", st(c)),
            ("active", st(a)),
            ("path", st(path)),
            ("dead", st(d)),
        ])
    };
    assert_eq!(
        rows,
        Json::Arr(vec![
            row("tm-a", "%1", "claude", "11", "/w", "0"),
            row("tm-b", "x", "zsh", "10", "", ""),
        ])
    );
    let calls = tmux.calls();
    assert_eq!(calls[0][..3], ["list-panes", "-a", "-F"]);
    // #12301: departure: a row tmux rewrote fails the call (#11543).
    let bad = ScriptedTmux::new().script("list-panes", "tm-a_%1_claude_11_/w_0\n");
    let err = pane_rows(&bad).err().ok_or("an unreadable row must fail")?;
    assert_eq!(err.class, "TmuxError");
    Ok(())
}

#[test]
fn exit_reason_reads_gone_dead_shell_and_claude() {
    let pane = |cmd: &str, active: &str, dead: &str| {
        obj(&[("cmd", st(cmd)), ("active", st(active)), ("dead", st(dead))])
    };
    let (claude, zsh) = (pane("claude", "11", "0"), pane("zsh", "10", "0"));
    let (dead, login) = (pane("claude", "11", "1"), pane("-zsh", "11", "0"));
    let cases: [(Vec<&Json>, Option<&str>); 6] = [
        (vec![], Some("tmux session gone")),
        (vec![&dead], Some("pane dead")),
        (vec![&zsh, &claude], None),
        (vec![&claude, &zsh], None),
        (vec![&dead, &zsh], Some("pane runs zsh, not Claude")),
        (vec![&zsh, &login], Some("pane runs -zsh, not Claude")),
    ];
    for (panes, want) in cases {
        assert_eq!(exit_reason(&panes).as_deref(), want, "{panes:?}");
    }
}
