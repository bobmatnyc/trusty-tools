//! #12301 wire-3f: `factory_overdue_alerts` live: the store update and the cue.
//!
//! Why: the live factory step was the last one in `fleet-poll-ledger.py`. It
//! is the one ledger step that types into a PM's pane, so every read it rests
//! on must succeed, and Python and Rust must never both send.
//! What: [`factory_live`] runs the factory check, applies its updates through
//! the store's `update(if_version)`, then sends the due cues through
//! `<root>/scripts/relay.sh <session> <cue>` (the script's argv, cwd and 60 s
//! bound) and stamps `<inbox>/factory-check.json`. Before each send it reads
//! the cutover marker again (it must say `live`) and tmux's sessions (the
//! Python poller's must be absent). One cycle starts at most one relay; other
//! due cues wait for a later cycle. `FACTORY_AUTOSEND` unset or `on` sends,
//! `off` holds, and any other value holds and is an `ERROR` line. A
//! missing or non-open band holds. A failed read is one `ERROR` line, so one
//! `step-factory_overdue` alert, and no send.
//! The relay's answer: `sent` with exit 0 is sent; a `SKIP` line with exit 1
//! or a `BUSY` line with exit 4 is refused, because `relay.sh` prints both
//! before its only `send-keys -l`; everything else is unknown: one
//! `factory_send_unknown` alert and no key (departure: the script presses C-u
//! after NOT-OURS, which can delete a draft of the owner).
//! This is the one file outside `tasks::track` that names the cue writers
//! (`factory_live_is_the_only_poller_file_naming_the_cue_writers`).
//! Test: `tests/ledger_factory_live.rs`, `tests/ledger_factory_store.rs`,
//! `rollback_waits_for_a_running_cycle_and_its_next_send_is_refused`
//! (tests/sched_rollback_lock.rs).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::ledger_dash::{DashDeps, class_line};
use super::ledger_factory::{collections, open};
use super::ledger_fleet::to_json;
use super::ledger_probe::FACTORY_CHECK;
use super::scripts::{ChildOutput, Subprocess};
use crate::SystemClock;
use crate::classify::{Alert, alert, parse_pane};
use crate::dashboard::store::py::PyStore;
use crate::il::json::{Json, obj};
use crate::poller::Config;
use crate::pyjson_load::{PyInt, PyValue};
use crate::questions::ExactTarget;
use crate::sched::Layout;
use crate::sched::cutover::{Mode, read_mode};
use crate::tasks::track::drive_io::{DashWrite, atomic_write, dumps, read_state};
use crate::tasks::track::factory::{FactoryRig, check};
use crate::tasks::track::factory_send::{
    CuePorts, MAX_SENDS, Relayed, SendPass, SendPaths, auto_send,
};
use crate::tasks::track::overdue::{Item, overdue_alert};
use crate::tasks::track::unrecorded;
use crate::tmux::Tmux;

/// How long one `relay.sh` run may take (the script's `timeout=60`).
pub const RELAY_TIMEOUT: Duration = Duration::from_secs(60);
/// The variable that turns the cues `on` (also when unset) or `off`.
pub const AUTOSEND_VAR: &str = "FACTORY_AUTOSEND";
/// The session `start-fleet-poll.sh` starts the Python poller in, whatever
/// `ARCHITECT_POLL_SESSION` says.
const PY_POLL_SESSION: &str = "tm-architect-poll";

/// What the live factory step needs besides the ledger steps' own seams.
pub struct FactoryLive<'a> {
    /// Starts `relay.sh`.
    pub runner: &'a dyn Subprocess,
    /// The poller's inbox.
    pub inbox: PathBuf,
    /// The live `poll-state.json`, for the stored band.
    pub state: PathBuf,
    /// The configured session of the Python poller.
    pub poll_session: String,
}

impl<'a> FactoryLive<'a> {
    /// The step over `cfg`'s live files.
    pub fn new(runner: &'a dyn Subprocess, cfg: &Config) -> Self {
        Self {
            runner,
            inbox: cfg.inbox.clone(),
            state: cfg.state(),
            poll_session: cfg.poll_session.clone(),
        }
    }
}

/// `["bash", "<root>/scripts/relay.sh", session, text]`, as the script runs it.
pub fn relay_argv(root: &Path, session: &str, text: &str) -> Vec<String> {
    vec![
        "bash".to_owned(),
        relay_script(root).to_string_lossy().into_owned(),
        session.to_owned(),
        text.to_owned(),
    ]
}

fn relay_script(root: &Path) -> PathBuf {
    root.join("scripts").join("relay.sh")
}

/// Why: only an answer that proves nothing was typed may be tried again
/// (#12301 ruling G).
/// What: see the module docs; a refusal must be the whole output, so a line
/// after typing never reads as one. The message is the last output line, else
/// the start of stderr, else the exit code.
/// Test: `relay_answers_are_read_fail_closed`.
pub fn read_answer(session: &str, out: &ChildOutput) -> (Relayed, String) {
    let text = out.stdout.trim();
    let last = text.lines().last().unwrap_or_default();
    let said = |word: &str| {
        last.strip_prefix(session)
            .and_then(|r| r.strip_prefix(' '))
            .and_then(|r| r.strip_prefix(word))
            .is_some_and(|r| r.starts_with(' '))
    };
    let refused = (out.code == Some(1) && said("SKIP")) || (out.code == Some(4) && said("BUSY"));
    let answer = if out.code == Some(0) && said("sent") {
        Relayed::Sent
    } else if refused && text == last {
        Relayed::Refused
    } else {
        Relayed::Unknown
    };
    let err: String = out.stderr.trim().chars().take(120).collect();
    let msg = if !last.is_empty() {
        last.to_owned()
    } else if !err.is_empty() {
        err
    } else {
        format!("relay.sh: no output, exit {:?}", out.code)
    };
    (answer, msg)
}

/// True when the pane shows an empty input box (or a dim suggestion) and
/// neither a turn, an agent timer nor a dialog: `factory_session_idle`.
fn idle_pane(capture: &str) -> bool {
    let p = parse_pane(capture);
    crate::classify_turn(capture).0.accepts_input()
        && crate::input_state_for_send(capture).accepts_input()
        && p.has_box
        && !p.busy
        && p.agents == 0
        && p.dialog.is_none()
}

/// The live [`CuePorts`].
struct LivePorts<'p> {
    live: &'p FactoryLive<'p>,
    tmux: &'p dyn Tmux,
    layout: Layout,
    logged: &'p mut Vec<String>,
    /// `(session, message)` per relay run, for the unknown alert.
    answers: Vec<(String, String)>,
}

impl CuePorts for LivePorts<'_> {
    fn idle(&mut self, session: &str) -> bool {
        // #13643: one exact-target spelling, shared with every other site.
        let target = ExactTarget::active_window(session);
        let args = ["capture-pane", "-t", target.as_target(), "-p", "-e"];
        match self.tmux.run(&args) {
            Ok(capture) => idle_pane(&capture),
            Err(e) => {
                self.logged
                    .push(format!("factory idle probe {session} ERROR {e}"));
                false
            }
        }
    }

    // #12301 finding 1: a rollback may have moved the mode since this cycle
    // started, and then starts the Python poller.
    fn ready(&mut self, _: &str) -> Result<(), String> {
        if self.live.inbox.join("poll.lock") != self.layout.poll_lock() {
            return Err(format!(
                "the inbox {} is not under the root, so a rollback cannot wait for this cycle",
                self.live.inbox.display()
            ));
        }
        match read_mode(&self.layout) {
            Ok(Mode::Live) => {}
            Ok(Mode::Shadow) => return Err("the cutover mode is shadow".to_owned()),
            Err(e) => return Err(format!("the cutover mode is not readable: {e}")),
        }
        let sessions = self
            .tmux
            .run(&["list-sessions", "-F", "#{session_name}"])
            .map_err(|e| format!("the tmux sessions are not readable: {e}"))?;
        let python = |l: &&str| *l == self.live.poll_session || *l == PY_POLL_SESSION;
        if let Some(s) = sessions.lines().map(str::trim).find(python) {
            return Err(format!("the Python poller's session {s} is running"));
        }
        let script = relay_script(&self.layout.root);
        if !script.is_file() {
            return Err(format!("{} is missing", script.display()));
        }
        Ok(())
    }

    fn send(&mut self, session: &str, text: &str) -> (Relayed, String) {
        let root = &self.layout.root;
        let argv = relay_argv(root, session, text);
        let (answer, msg) = match self.live.runner.output_in(&argv, root, RELAY_TIMEOUT) {
            Ok(out) => read_answer(session, &out),
            Err(e) => (Relayed::Unknown, format!("relay.sh: {e}")),
        };
        self.answers.push((session.to_owned(), msg.clone()));
        (answer, msg)
    }

    // #12301 gap 4: the scheduler kills a poll at 120 s, and one relay may
    // take RELAY_TIMEOUT, so a second could be cut off as `unknown`.
    fn max_relays(&self) -> usize {
        1
    }
}

/// Why: the owner's hold switch must not send on a value it does not know.
/// What: unset or `on` is true, `off` false, whatever the case and the outer
/// spaces (departure: the script sends on everything but the exact `off`).
/// Test: `factory_autosend_holds_on_every_value_but_on`.
///
/// # Errors
/// Any other value; the caller sends nothing and logs it.
fn autosend(value: Option<String>) -> Result<bool, String> {
    let Some(value) = value else {
        return Ok(true);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "on" => Ok(true),
        "off" => Ok(false),
        other => {
            let shown: String = other.chars().take(20).collect();
            Err(format!(
                "{AUTOSEND_VAR} is {shown:?}, neither on nor off: no cue is sent"
            ))
        }
    }
}

/// The records of the sends as they were before the Python poller was stopped.
pub struct SendRecords(Json);

/// Why: a cutover refuses before it stops anything when the records or the
/// store cannot be read (#12301).
/// What: reads all that [`hold_unrecorded`] needs and changes no record.
/// Test: `cutover_refuses_unreadable_records_or_store_and_changes_nothing`.
///
/// # Errors
/// What cannot be read.
pub fn read_records(checkout: &Path) -> Result<SendRecords, String> {
    let paths = SendPaths::inbox(&checkout.join("inbox"));
    let state = unrecorded::send_state(&paths.state)?;
    unrecorded::hold(&store_items(checkout)?, &mut state.clone(), &paths)?;
    Ok(SendRecords(state))
}

/// Why: no poller may type a cue again that the Python poller may have typed
/// without a record (#12301).
/// What: marks these cues as used up in `factory-send.json` and returns their
/// sessions; see `tasks::track::unrecorded`. `before` stands in for records
/// the poller's death cut off in the middle of its own save. Nothing to mark:
/// the file is not written. Call it only while no poller runs.
/// Test: `cutover_holds_a_cue_typed_without_a_record`,
/// `cutover_survives_a_poller_killed_in_its_save`.
///
/// # Errors
/// The records or the store cannot be read, or the records not written.
pub fn hold_unrecorded(
    checkout: &Path,
    before: Option<SendRecords>,
) -> Result<Vec<String>, String> {
    let paths = SendPaths::inbox(&checkout.join("inbox"));
    let (mut state, cut) = match (unrecorded::send_state(&paths.state), before) {
        (Ok(state), _) => (state, false),
        (Err(_), Some(SendRecords(state))) => (state, true),
        (Err(e), None) => return Err(e),
    };
    let held = unrecorded::hold(&store_items(checkout)?, &mut state, &paths)?;
    if cut || !held.is_empty() {
        unrecorded::save(&state, &paths)?;
    }
    Ok(held)
}

/// The items of the checkout's own store, the one the live step uses: the
/// scheduler hands its poll job no `DASHBOARD_ROOT`.
fn store_items(checkout: &Path) -> Result<Vec<Item>, String> {
    let d = DashDeps {
        env: &|_| None,
        cwd: checkout.to_path_buf(),
        clock: Arc::new(SystemClock),
    };
    let store = d
        .open(checkout, Some("poller"))
        .map_err(|e| class_line(&e))?;
    Ok(collections(&store)?.0)
}

/// Applies the check's updates, each pinned to the version it was read at.
fn apply(store: &PyStore, writes: &[DashWrite]) -> Result<(), String> {
    let text = |s: &str| PyValue::Str(s.to_owned());
    for w in writes {
        let version = PyValue::Int(PyInt::Small(w.version));
        let data = crate::pyval::from_json(&w.data);
        store
            .update(
                &text(w.coll),
                &text(&w.id),
                Some(&data),
                Some(&version),
                None,
            )
            .map_err(|e| class_line(&e))?;
    }
    Ok(())
}

/// The check's overdue rows, and the store as it is after the updates.
struct Checked {
    rows: Vec<(String, String, String)>,
    items: Vec<Item>,
    sessions: Vec<Item>,
    rig: FactoryRig,
}

/// `factory_tasks.check(now, write=True)`, then the collections again.
fn checked(
    live: &FactoryLive<'_>,
    d: &DashDeps<'_>,
    checkout: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    now: f64,
) -> Result<Checked, String> {
    let (store, rig) = open(d, checkout, env)?;
    let (items, sessions) = collections(&store)?;
    let found = check(now, &items, &sessions, &live.inbox, &rig, true)?;
    apply(&store, &found.writes)?;
    let (items, sessions) = collections(&store)?;
    Ok(Checked {
        rows: found.overdue,
        items,
        sessions,
        rig,
    })
}

/// The stored builder band; a state file that exists must be readable.
fn band(state: &Path) -> Result<Option<String>, String> {
    Ok(read_state(state)?.and_then(|s| s.get("band").and_then(Json::as_str).map(str::to_owned)))
}

/// `factory_send_maxed`, or `factory_send_unknown` (the port's own).
fn send_alert(
    outcome: &str,
    session: &str,
    answers: &[(String, String)],
    now: f64,
) -> Option<Alert> {
    let (kind, detail) = match outcome {
        "maxed_alert" => (
            "factory_send_maxed",
            format!(
                "{session}: factory cue sent {MAX_SENDS} times without a reported run; auto-send stopped"
            ),
        ),
        "unknown_alert" => {
            let why = answers
                .iter()
                .rev()
                .find(|(s, _)| s == session)
                .map_or("the poller stopped during the send", |(_, m)| m.as_str());
            (
                "factory_send_unknown",
                format!(
                    "{session}: factory cue not confirmed; text may be left in the input box of pane ={session}:; not sent again for this due time ({why})"
                ),
            )
        }
        _ => return None,
    };
    // Python's `f"{n}@{now // 86400}"`, a float.
    let fp = format!("{session}@{:.1}", (now / 86_400.0).floor());
    Some(alert(kind, &fp, &detail, session, "", now))
}

/// `factory-check.json`: `{"ts", "overdue", "sends"}`, which
/// `runtime_selftest.py` reads.
fn stamp(
    inbox: &Path,
    now: f64,
    rows: &[(String, String, String)],
    outcomes: &[(String, String)],
) -> Result<(), String> {
    let mut sends = Json::Obj(Vec::new());
    for (name, outcome) in outcomes {
        sends.set(name, outcome.as_str());
    }
    let overdue = rows.iter().map(|(_, s, _)| s.as_str().into()).collect();
    let doc = obj([
        ("ts", Json::Float(now)),
        ("overdue", Json::Arr(overdue)),
        ("sends", sends),
    ]);
    atomic_write(&inbox.join(FACTORY_CHECK), &dumps(&doc))
}

/// Why: `factory_overdue_alerts(now)`, the live step.
/// What: see the module docs; every failure is pushed to `logged`.
/// Test: `factory_live_sends_a_due_cue_with_the_scripts_argv`,
/// `factory_live_failed_reads_send_nothing`.
pub(super) fn factory_live(
    live: &FactoryLive<'_>,
    tmux: &dyn Tmux,
    d: &DashDeps<'_>,
    checkout: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    now: f64,
    logged: &mut Vec<String>,
) -> Vec<Json> {
    let c = match checked(live, d, checkout, env, now) {
        Ok(c) => c,
        Err(line) => {
            logged.push(format!("factory tasks ERROR {line}"));
            return Vec::new();
        }
    };
    let mut pass = SendPass::default();
    let mut answers = Vec::new();
    let send = autosend(env(AUTOSEND_VAR)).unwrap_or_else(|e| {
        pass.error = Some(e);
        false
    });
    if send {
        let mut ports = LivePorts {
            live,
            tmux,
            // `Layout` needs a home only for artifact paths, not read here.
            layout: Layout::new(checkout, checkout),
            logged: &mut *logged,
            answers: Vec::new(),
        };
        let paths = SendPaths::inbox(&live.inbox);
        pass = band(&live.state)
            .and_then(|b| {
                let (items, sessions) = (&c.items, &c.sessions);
                auto_send(
                    now,
                    items,
                    sessions,
                    &mut ports,
                    &paths,
                    &c.rig,
                    b.as_deref(),
                )
            })
            .unwrap_or_else(|e| SendPass {
                error: Some(e),
                ..SendPass::default()
            });
        answers = ports.answers;
    }
    let mut out: Vec<Alert> = overdue_alert(&c.rows, now).into_iter().collect();
    for (name, outcome) in &pass.outcomes {
        if matches!(
            outcome.as_str(),
            "sent" | "refused" | "unknown_alert" | "maxed_alert"
        ) {
            logged.push(format!("factory auto-send {name}: {outcome}"));
        }
        out.extend(send_alert(outcome, name, &answers, now));
    }
    if let Some(e) = &pass.error {
        logged.push(format!("factory auto-send ERROR {e}"));
    }
    if let Err(e) = stamp(&live.inbox, now, &c.rows, &pass.outcomes) {
        logged.push(format!("factory check stamp ERROR {e}"));
    }
    out.iter().map(to_json).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #12301 ruling B: an update read at an older version is refused, so the
    /// step stops before it can send on values another writer replaced.
    #[test]
    fn a_stale_version_stops_the_update() {
        let dir = tempfile::tempdir().expect("tmp");
        let items = dir.path().join("local/owner-queue/items");
        std::fs::create_dir_all(&items).expect("items");
        let body = r#"{"version": 3, "kind": "task", "status": "open", "title": "t"}"#;
        std::fs::write(items.join("T05.json"), body).expect("item");
        let env = |_: &str| -> Option<String> { None };
        let d = DashDeps {
            env: &env,
            cwd: dir.path().to_path_buf(),
            clock: Arc::new(crate::FakeClock::new(1_796_025_600.0)),
        };
        let store = d.open(dir.path(), Some("poller")).expect("store");
        let write = |version: i64| DashWrite {
            op: "update",
            coll: "items",
            id: "T05".to_owned(),
            version,
            data: obj([("title", "new".into())]),
        };
        let err = apply(&store, &[write(2)]).expect_err("stale");
        assert!(err.starts_with("Conflict: "), "{err}");
        let kept = std::fs::read_to_string(items.join("T05.json")).expect("item");
        assert_eq!(kept, body);
        apply(&store, &[write(3)]).expect("current version");
        let now = std::fs::read_to_string(items.join("T05.json")).expect("item");
        assert!(now.contains("new"), "{now}");
    }
}
