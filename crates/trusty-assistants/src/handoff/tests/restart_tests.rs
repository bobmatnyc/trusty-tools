//! #13648: a tc handoff across a tcode restart, against a socket-level fake
//! tcode with TWO durable stores.
//!
//! Why: after a restart tcode restores `session.status` only from its BOOT
//! project's store, while `task.run` and `session.create` look a managed id
//! up in the REQUEST's project. With the handoff's `project_dir` ≠ the boot
//! project, a replay that read `session.status` alone would miss a finished
//! session and start a second run. A read (`--status`, `--result`, the
//! finish tick) uses `session.status` alone and creates nothing.
//! What: [`FakeTcode`] answers `session.status`, `session.create` and
//! `task.run` on a real socket (`crate::uds_mock`), so the real `UdsTc`,
//! `LiveTargets` and `TcFinishReader` run unchanged. Like real tcode, its
//! mint answers `running`, a restore turns a non-terminal status into
//! `failed`, and `task.run` refuses a `failed` session with `-32003`.
//! Test: this file IS the test.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};

use super::super::ledger::{self, Ledger, LedgerRecord, Outcome};
use super::super::notify::{FinishPoster, TcFinishReader, notify_home};
use super::super::status::{
    EXIT_NO_RESULT, EXIT_STATE_UNAVAILABLE, LiveTargets, StatusQuery, StatusReport, has_no_result,
    is_state_unavailable, render_result, status,
};
use super::super::{
    CallError, Clients, HandoffArgs, HandoffError, HandoffReport, StdioTm, Target, TcClient, UdsTc,
    handoff,
};
use super::{FakeArchitect, FakeTm, home, project_home};
use crate::ask::threads::ThreadRef;
use crate::assistants::AssistantHome;
use crate::uds_mock::{self, MockMemoryDaemon, RpcError};

const TASK: &str = "build it";
const KEY: &str = "k1";
const MANAGED: &str = "3f2a4c1e-8b7d-4e5f-9a0b-1c2d3e4f5a6b";

/// tcode's terminal status words (`SessionStatus::is_terminal`).
const TERMINAL: [&str; 5] = [
    "cancelled",
    "finished",
    "failed",
    "deadline_exceeded",
    "turn_cap_exceeded",
];

/// What the fake tcode holds: live sessions, one durable store per project,
/// and every call in order.
#[derive(Default)]
struct TcodeState {
    boot: PathBuf,
    live: HashMap<String, Value>,
    stores: HashMap<PathBuf, HashMap<String, Value>>,
    log: Vec<String>,
    /// The next `task.run` runs but answers no `session_id` (reply lost).
    lose_reply: bool,
    /// Answer `session.status` with this error code instead.
    status_error: Option<i64>,
    /// How many times `session.create` minted a new record, per id.
    minted: HashMap<String, usize>,
}

impl TcodeState {
    /// Keep `session` live and in `project`'s store. #13648: a call with no
    /// project records nothing.
    fn persist(&mut self, project: Option<&Path>, session: &Value) {
        let Some(project) = project else { return };
        let id = session["id"].as_str().unwrap_or_default().to_string();
        self.live.insert(id.clone(), session.clone());
        self.stores
            .entry(project.to_path_buf())
            .or_default()
            .insert(id, session.clone());
    }

    /// `lookup_managed`: live, else the REQUEST project's store, restored
    /// as tcode's `insert_restored` does: a non-terminal status had no live
    /// process, so it comes back `failed`.
    fn lookup(&mut self, id: &str, project: Option<&Path>) -> Option<Value> {
        if let Some(s) = self.live.get(id) {
            return Some(s.clone());
        }
        let mut found = self.stores.get(project?)?.get(id)?.clone();
        if !TERMINAL.contains(&found["status"].as_str().unwrap_or_default()) {
            found["status"] = json!("failed");
        }
        self.live.insert(id.to_string(), found.clone());
        Some(found)
    }

    fn call(&mut self, method: &str, p: &Value) -> Result<Value, RpcError> {
        let id = p["session_id"]
            .as_str()
            .or_else(|| p["managed_session_id"].as_str())
            .unwrap_or("-")
            .to_string();
        let project = p["project"].as_str().map(PathBuf::from);
        let project = project.as_deref();
        self.log.push(format!("{method}:{id}"));
        match method {
            // tcode restores a `session.*` id from its BOOT project only.
            "session.status" => {
                if let Some(code) = self.status_error {
                    return Err(RpcError::new(code, "method not found"));
                }
                let boot = self.boot.clone();
                self.lookup(&id, Some(boot.as_path()))
                    .ok_or_else(|| RpcError::new(-32007, "session_not_found"))
            }
            "session.create" => {
                assert_eq!(p["delegate"], json!(true), "task.run's delegating shape");
                assert_eq!(p["task"], json!(TASK));
                if let Some(found) = self.lookup(&id, project) {
                    return Ok(found);
                }
                // Real tcode's mint moves the session to `running` before it
                // replies; it never answers `created` for a minted session.
                let minted = json!({"id": id, "status": "running", "no_delegate": false});
                // #13648: with no project no record is minted.
                if project.is_some() {
                    *self.minted.entry(id.clone()).or_default() += 1;
                }
                self.persist(project, &minted);
                Ok(minted)
            }
            "task.run" => {
                let found = self.lookup(&id, project);
                // `begin_execution` refuses a failed or deadline-exceeded
                // session with `-32003 invalid_argument`.
                if let Some(status) = found.as_ref().and_then(|s| s["status"].as_str())
                    && matches!(status, "failed" | "deadline_exceeded")
                {
                    let text = format!("session {id} is already terminal");
                    return Err(RpcError::new(-32003, text));
                }
                let mut session = found.unwrap_or_else(|| json!({"id": id, "no_delegate": false}));
                session["status"] = json!("finished");
                session["result"] = json!({"summary": format!("done: {TASK}")});
                self.persist(project, &session);
                if std::mem::take(&mut self.lose_reply) {
                    return Ok(json!({}));
                }
                Ok(json!({"session_id": id, "status": "finished"}))
            }
            other => Err(RpcError::new(-32601, format!("unknown method {other}"))),
        }
    }
}

/// A fake tcode on a real socket; its boot project is its own temp dir.
struct FakeTcode {
    state: Arc<Mutex<TcodeState>>,
    daemon: MockMemoryDaemon,
    _boot: tempfile::TempDir,
}

impl FakeTcode {
    async fn spawn() -> Self {
        let boot = tempfile::tempdir().expect("boot project");
        let state = Arc::new(Mutex::new(TcodeState {
            boot: boot.path().to_path_buf(),
            ..TcodeState::default()
        }));
        let shared = Arc::clone(&state);
        let daemon = uds_mock::spawn(move |method, params| {
            let answer = shared.lock().expect("tcode").call(method, &params);
            Box::pin(async move { answer })
        })
        .await;
        Self {
            state,
            daemon,
            _boot: boot,
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut TcodeState) -> T) -> T {
        f(&mut self.state.lock().expect("tcode"))
    }

    /// A tcode restart: every live session is gone; the stores stay.
    fn restart(&self) {
        self.with(|s| s.live.clear());
    }

    fn log(&self) -> Vec<String> {
        self.with(|s| s.log.clone())
    }

    fn runs(&self) -> usize {
        self.log()
            .iter()
            .filter(|l| l.starts_with("task.run"))
            .count()
    }

    /// Durable records of `id`, one per project store holding it, and how
    /// many times `session.create` minted it.
    fn records(&self, id: &str) -> (usize, usize) {
        self.with(|s| {
            let stored = s.stores.values().filter(|st| st.contains_key(id)).count();
            (stored, s.minted.get(id).copied().unwrap_or_default())
        })
    }

    /// The `task.run` lines of the log.
    fn run_lines(&self) -> Vec<String> {
        let runs = self.log().into_iter();
        runs.filter(|l| l.starts_with("task.run")).collect()
    }

    /// How many `session.create` calls the log holds.
    fn creates(&self) -> usize {
        let log = self.log();
        log.iter()
            .filter(|l| l.starts_with("session.create"))
            .count()
    }

    fn client(&self) -> UdsTc {
        UdsTc::new(self.daemon.socket())
    }

    fn reader(&self) -> LiveTargets {
        LiveTargets {
            tm: StdioTm::new("tm"),
            tc: self.client(),
        }
    }
}

/// A poster that counts the finished turns it was given.
#[derive(Default)]
struct CountingPoster {
    posts: Mutex<Vec<String>>,
}

#[async_trait]
impl FinishPoster for CountingPoster {
    async fn post_finished(&self, _: &str, text: &str, _: &ThreadRef) -> Result<String, String> {
        self.posts.lock().expect("posts").push(text.to_string());
        Ok("noted".into())
    }
}

async fn run(home: &AssistantHome, tc: &UdsTc) -> Result<HandoffReport, HandoffError> {
    let (tm, architect) = (FakeTm::default(), FakeArchitect::default());
    let args = HandoffArgs {
        instance: "izzie".into(),
        target: Target::Tc,
        key: Some(KEY.into()),
        task: TASK.into(),
    };
    handoff(
        home,
        &args,
        Clients {
            tm: &tm,
            tc,
            architect: &architect,
        },
    )
    .await
}

/// A key whose intent under [`MANAGED`] has an `outcome_unknown` answer.
async fn seed_unknown(home: &AssistantHome) {
    seed(
        home,
        Outcome::OutcomeUnknown {
            error: "tcode task.run: reply lost".into(),
        },
    )
    .await;
}

/// A key recorded as dispatched under [`MANAGED`]; tcode may hold no record.
async fn seed_dispatched(home: &AssistantHome) {
    let handle = MANAGED.into();
    let outcome = Outcome::Dispatched {
        handle,
        tm_session: None,
    };
    seed(home, outcome).await;
}

/// A key whose intent under [`MANAGED`] has `result` as its answer.
async fn seed(home: &AssistantHome, result: Outcome) {
    let mut ledger = Ledger::open(&Ledger::path_for(home)).await.expect("open");
    for record in [
        LedgerRecord::Intent {
            v: ledger::LEDGER_RECORD_VERSION,
            key: KEY.into(),
            at: ledger::now(),
            target: Target::Tc,
            task: TASK.into(),
            managed_session_id: Some(MANAGED.into()),
        },
        LedgerRecord::Done {
            v: ledger::LEDGER_RECORD_VERSION,
            key: KEY.into(),
            at: ledger::now(),
            result,
        },
    ] {
        ledger.append(record).expect("append");
    }
}

/// Why: #13648 critic HIGH (i) — a run finished, its reply was lost, and
/// tcode restarted with another boot project. The replay finds the session
/// through `session.create` in the handoff's project and records it with no
/// second run; the tick posts one finished turn. After a second restart a
/// `--result` read cannot find it: state unavailable, nothing created and
/// no new run.
/// Test: itself.
#[tokio::test]
async fn a_finished_run_survives_a_restart_in_another_project_and_never_runs_twice() {
    let (_root, _project, home) = project_home();
    let tcode = FakeTcode::spawn().await;
    tcode.with(|s| s.lose_reply = true);
    let lost = run(&home, &tcode.client()).await.expect_err("reply lost");
    assert!(
        matches!(lost, HandoffError::OutcomeUnknown { .. }),
        "{lost}"
    );
    tcode.restart();

    let replay = run(&home, &tcode.client()).await.expect("reconciled");
    assert!(replay.replayed, "recorded as dispatched, nothing sent");
    let poster = CountingPoster::default();
    let reader = TcFinishReader::at(tcode.daemon.socket());
    let pass = notify_home(&home, &reader, &poster).await;
    assert!(pass.errors.is_empty(), "{:?}", pass.errors);
    notify_home(&home, &reader, &poster).await;
    let posts = poster.posts.lock().expect("posts").clone();
    assert_eq!(posts.len(), 1, "exactly one finished turn: {posts:?}");
    assert!(posts[0].contains("done: build it"), "{}", posts[0]);
    assert_eq!(tcode.runs(), 1, "one task.run in total: {:?}", tcode.log());

    tcode.restart();
    let creates = tcode.creates();
    let query = StatusQuery::Key(KEY.into());
    let report = status(&home, &query, &tcode.reader())
        .await
        .expect("status");
    // See #13658: a cross-project read after a restart needs session.status with a project
    assert!(is_state_unavailable(&report), "{report:?}");
    assert_eq!(result_exit(&report), EXIT_STATE_UNAVAILABLE, "{report:?}");
    assert!(!render_result(&report).contains("done:"), "{report:?}");
    assert_eq!(tcode.creates(), creates, "a read creates nothing");
    assert_eq!(tcode.runs(), 1, "a read never runs: {:?}", tcode.log());
}

/// Why: #13648 critic HIGH (ii) — no record anywhere. A status read sends
/// `session.status` alone, creates nothing and reports the state unknown to
/// tcode; the replay then mints and runs once under the same id.
/// Test: itself.
#[tokio::test]
async fn with_no_record_a_status_read_sends_nothing_more_and_the_replay_runs_once() {
    let (_root, _project, home) = project_home();
    seed_unknown(&home).await;
    let tcode = FakeTcode::spawn().await;
    let query = StatusQuery::Key(KEY.into());

    let report = status(&home, &query, &tcode.reader())
        .await
        .expect("status");
    let why = report.state_unavailable.clone().unwrap_or_default();
    assert!(why.contains("unknown to tcode"), "{report:?}");
    let (st, cr) = (
        format!("session.status:{MANAGED}"),
        format!("session.create:{MANAGED}"),
    );
    assert_eq!(tcode.log(), vec![st.clone()]);

    let replay = run(&home, &tcode.client()).await.expect("dispatched");
    assert_eq!((replay.handle.as_str(), replay.replayed), (MANAGED, false));
    let run_line = format!("task.run:{MANAGED}");
    assert_eq!(tcode.log(), vec![st.clone(), st, cr, run_line]);
}

/// Why: #13648 — lost work: a read that minted a
/// `running` session made the retry adopt it and never run the task. Now a
/// read creates nothing, and the allowed retry of the `outcome_unknown` key
/// sends exactly one `task.run`, under the original managed id.
/// Test: itself.
#[tokio::test]
async fn a_read_then_an_allowed_retry_of_an_outcome_unknown_key_runs_the_task_once() {
    let (_root, _project, home) = project_home();
    seed_unknown(&home).await;
    let tcode = FakeTcode::spawn().await;
    let key = StatusQuery::Key(KEY.into());
    assert_empty_read(&read(&home, &tcode, &key).await, &tcode, EXIT_NO_RESULT);

    let retry = run(&home, &tcode.client()).await.expect("dispatched");
    assert_eq!((retry.handle.as_str(), retry.replayed), (MANAGED, false));
    let once = vec![format!("task.run:{MANAGED}")];
    assert_eq!(tcode.run_lines(), once, "{:?}", tcode.log());
    let done = read(&home, &tcode, &key).await;
    assert_eq!(render_result(&done), "done: build it\n");
    assert_eq!(result_exit(&done), 0, "{done:?}");
}

/// Why: #13648 critic MEDIUM — the reply was lost BEFORE tcode accepted the
/// run. The replay reads, finds no run, and runs once more under the same id.
/// Test: itself.
#[tokio::test]
async fn a_reply_lost_before_tcode_accepted_runs_once_more_under_the_same_id() {
    let (_root, _project, home) = project_home();
    seed_unknown(&home).await;
    let tcode = FakeTcode::spawn().await;
    let report = run(&home, &tcode.client()).await.expect("dispatched");
    assert_eq!(report.handle, MANAGED);
    assert_eq!(tcode.runs(), 1, "{:?}", tcode.log());
    assert_eq!(
        tcode.log().last().map(String::as_str),
        Some(format!("task.run:{MANAGED}").as_str())
    );
}

/// Why: #13648 critic MEDIUM — a `session.status` error other than `-32007`
/// or `-32011` (here `-32601`) is `NotSent`: the replay fails, nothing is
/// created and nothing runs.
/// Test: itself.
#[tokio::test]
async fn another_status_error_is_not_sent_and_runs_nothing() {
    let (_root, _project, home) = project_home();
    seed_unknown(&home).await;
    let tcode = FakeTcode::spawn().await;
    tcode.with(|s| s.status_error = Some(-32601));
    let err = run(&home, &tcode.client()).await.expect_err("refused");
    assert!(matches!(err, HandoffError::Failed { .. }), "{err}");
    assert_eq!(tcode.log(), vec![format!("session.status:{MANAGED}")]);
    let direct = tcode
        .client()
        .session_exists(MANAGED, None, TASK)
        .await
        .expect_err("not sent");
    assert!(matches!(direct, CallError::NotSent(_)), "{direct:?}");
}

/// Why: #13648 — an `outcome_unknown` key on an instance with no
/// `project_dir`. The read cannot find the run in the handoff's project, so
/// the retry stays `outcome_unknown` and sends tcode nothing.
/// Test: itself.
#[tokio::test]
async fn an_outcome_unknown_retry_with_no_project_stays_unknown_and_calls_no_tcode() {
    let (_root, home) = home();
    seed_unknown(&home).await;
    let tcode = FakeTcode::spawn().await;
    let err = run(&home, &tcode.client())
        .await
        .expect_err("still unknown");
    assert!(
        matches!(&err, HandoffError::OutcomeUnknown { detail, .. }
            if detail == "tcode task.run: reply lost"),
        "{err}"
    );
    assert!(tcode.log().is_empty(), "no tcode call: {:?}", tcode.log());
    assert_eq!(tcode.records(MANAGED), (0, 0));
}

/// Why: #13648 — the fake records nothing for a call with no project: no
/// mint, no store row, no live session. A later read of the key finds
/// nothing and reports the state unavailable.
/// Test: itself.
#[tokio::test]
async fn a_projectless_call_leaves_no_record_and_a_read_finds_none() {
    let (_root, home) = home();
    seed_dispatched(&home).await;
    let tcode = FakeTcode::spawn().await;
    let tc = tcode.client();
    let held = tc.session_exists(MANAGED, None, TASK).await.expect("read");
    assert!(!held, "a mint holds no run");
    let handle = tc.task_run(TASK, None, Some(MANAGED)).await.expect("run");
    assert_eq!(handle, MANAGED);
    assert_eq!(tcode.records(MANAGED), (0, 0), "{:?}", tcode.log());

    let query = StatusQuery::Key(KEY.into());
    let report = status(&home, &query, &tcode.reader())
        .await
        .expect("status");
    assert!(is_state_unavailable(&report), "{report:?}");
    assert_eq!(result_exit(&report), EXIT_STATE_UNAVAILABLE, "{report:?}");
    assert!(!render_result(&report).contains("done:"), "{report:?}");
}

/// Why: #13648 — a run started in the handoff's project, its reply was lost,
/// and tcode restarted before it finished, so that project's store holds it
/// `running`. The replay's `session.create` restores it as `failed`, which
/// is not a mint: the handoff adopts it and sends no `task.run`, which tcode
/// would refuse with `-32003`.
/// Test: itself.
#[tokio::test]
async fn a_replay_adopts_a_session_restored_as_failed_and_sends_no_run() {
    let (_root, project, home) = project_home();
    seed_unknown(&home).await;
    let tcode = FakeTcode::spawn().await;
    let started = json!({"id": MANAGED, "status": "running", "no_delegate": false});
    tcode.with(|s| s.persist(Some(project.path()), &started));
    tcode.restart();

    let replay = run(&home, &tcode.client()).await.expect("adopted");
    assert_eq!((replay.handle.as_str(), replay.replayed), (MANAGED, true));
    let (st, cr) = (
        format!("session.status:{MANAGED}"),
        format!("session.create:{MANAGED}"),
    );
    assert_eq!(tcode.log(), vec![st.clone(), cr.clone()], "no task.run");
    let restored = tcode.with(|s| s.live.get(MANAGED).cloned());
    let restored = restored.expect("restored");
    assert_eq!(restored["status"], json!("failed"), "{restored}");
    let again = run(&home, &tcode.client()).await.expect("replayed");
    assert_eq!((again.handle.as_str(), again.replayed), (MANAGED, true));
    assert_eq!(tcode.log(), vec![st, cr], "a dispatched key sends nothing");

    // The run the handoff did not send: tcode refuses it on a failed session.
    let refused = tcode
        .client()
        .task_run(TASK, Some(project.path()), Some(MANAGED))
        .await
        .expect_err("refused");
    assert!(
        matches!(&refused, CallError::NotSent(d) if d.contains("-32003")),
        "{refused:?}"
    );
}

/// The two ledger shapes a read meets a missing managed session in, with the
/// exit status `--result` maps each to: a dispatched key has a handle, so its
/// unread state exits [`EXIT_STATE_UNAVAILABLE`]; an `outcome_unknown` key
/// has none, so `--result` prints `no result` for the ledger state and exits
/// [`EXIT_NO_RESULT`] (#12797).
const SHAPES: [(bool, u8); 2] = [(true, EXIT_STATE_UNAVAILABLE), (false, EXIT_NO_RESULT)];

/// Seed a dispatched key when `dispatched`, else an `outcome_unknown` one.
async fn seed_shape(home: &AssistantHome, dispatched: bool) {
    if dispatched {
        seed_dispatched(home).await;
    } else {
        seed_unknown(home).await;
    }
}

/// The exit status `ta handoff --result` gives `report`, decided as
/// `status::run` decides it.
fn result_exit(report: &StatusReport) -> u8 {
    if has_no_result(report) {
        EXIT_NO_RESULT
    } else if is_state_unavailable(report) {
        EXIT_STATE_UNAVAILABLE
    } else {
        0
    }
}

async fn read(home: &AssistantHome, tcode: &FakeTcode, query: &StatusQuery) -> StatusReport {
    status(home, query, &tcode.reader()).await.expect("status")
}

/// A read, before any replay, of a managed id tcode holds no record of: no
/// `session.create` and no run, the state unavailable, `--result` exits
/// `exit`, and nothing reads as completed.
fn assert_empty_read(report: &StatusReport, tcode: &FakeTcode, exit: u8) {
    assert_eq!(
        tcode.creates(),
        0,
        "a read creates nothing: {:?}",
        tcode.log()
    );
    let why = report.state_unavailable.as_deref().unwrap_or_default();
    assert!(why.contains("unknown to tcode"), "{report:?}");
    assert_eq!(result_exit(report), exit, "{report:?}");
    let text = render_result(report);
    if exit == EXIT_STATE_UNAVAILABLE {
        assert!(text.starts_with("state unavailable: "), "{text}");
    } else {
        assert_eq!(text, "no result\nstate: outcome_unknown\n");
    }
    assert!(!text.contains("done:"), "{text}");
    assert_ne!(report.finished, Some(true), "{report:?}");
    assert_ne!(report.state.as_deref(), Some("finished"), "{report:?}");
    assert_eq!(tcode.runs(), 0, "a read never runs: {:?}", tcode.log());
}

/// Why: #13648 (a) — a read of a managed id tcode holds no record of, before
/// any replay, sends no `task.run` and reports the state unavailable.
/// Test: itself.
#[tokio::test]
async fn a_read_before_any_replay_runs_nothing_and_reports_the_state_unavailable() {
    for (dispatched, exit) in SHAPES {
        let (_root, _project, home) = project_home();
        seed_shape(&home, dispatched).await;
        let tcode = FakeTcode::spawn().await;
        let report = read(&home, &tcode, &StatusQuery::Key(KEY.into())).await;
        assert_empty_read(&report, &tcode, exit);
    }
}

/// Why: #13648 (b) — the same read after each of two tcode restarts; no
/// read creates a session for a later one to find.
/// Test: itself.
#[tokio::test]
async fn a_read_after_a_tcode_restart_runs_nothing_and_reports_the_state_unavailable() {
    for (dispatched, exit) in SHAPES {
        let (_root, _project, home) = project_home();
        seed_shape(&home, dispatched).await;
        let tcode = FakeTcode::spawn().await;
        let query = StatusQuery::Key(KEY.into());
        tcode.restart();
        assert_empty_read(&read(&home, &tcode, &query).await, &tcode, exit);
        tcode.restart();
        assert_empty_read(&read(&home, &tcode, &query).await, &tcode, exit);
    }
}

/// Why: #13648 (c) — a read leaves no session, so a missing managed id
/// never reads as a completed run: repeated reads, with and without a
/// restart, the finish tick and a `--session` read give no `done:` result
/// and no state, and tcode holds no record of the id.
/// Test: itself.
#[tokio::test]
async fn a_missing_managed_id_never_reads_as_completed() {
    let (_root, _project, home) = project_home();
    seed_dispatched(&home).await;
    let tcode = FakeTcode::spawn().await;
    let key = StatusQuery::Key(KEY.into());
    let poster = CountingPoster::default();
    let reader = TcFinishReader::at(tcode.daemon.socket());
    for restart in [false, false, true] {
        if restart {
            tcode.restart();
        }
        let report = read(&home, &tcode, &key).await;
        assert_empty_read(&report, &tcode, EXIT_STATE_UNAVAILABLE);
        notify_home(&home, &reader, &poster).await;
    }
    let session = StatusQuery::Session {
        target: Target::Tc,
        id: MANAGED.into(),
    };
    let direct = read(&home, &tcode, &session).await;
    assert_empty_read(&direct, &tcode, EXIT_STATE_UNAVAILABLE);
    let posts = poster.posts.lock().expect("posts").clone();
    assert!(posts.is_empty(), "no finished turn: {posts:?}");
    assert_eq!(tcode.records(MANAGED), (0, 0), "{:?}", tcode.log());
}

/// Why: #13648 (d) — after reads, one across a restart, an allowed retry of
/// the `outcome_unknown` key runs exactly once, under the original managed
/// id; later replays, across a restart, send nothing.
/// Test: itself.
#[tokio::test]
async fn an_allowed_retry_after_reads_runs_once_under_the_managed_id() {
    let (_root, _project, home) = project_home();
    seed_unknown(&home).await;
    let tcode = FakeTcode::spawn().await;
    let key = StatusQuery::Key(KEY.into());
    assert_empty_read(&read(&home, &tcode, &key).await, &tcode, EXIT_NO_RESULT);
    tcode.restart();
    assert_empty_read(&read(&home, &tcode, &key).await, &tcode, EXIT_NO_RESULT);

    let retry = run(&home, &tcode.client()).await.expect("dispatched");
    assert_eq!((retry.handle.as_str(), retry.replayed), (MANAGED, false));
    let done = read(&home, &tcode, &key).await;
    assert_eq!(render_result(&done), "done: build it\n");
    assert_eq!(result_exit(&done), 0, "{done:?}");
    for restart in [false, true] {
        if restart {
            tcode.restart();
        }
        let again = run(&home, &tcode.client()).await.expect("replayed");
        assert_eq!((again.handle.as_str(), again.replayed), (MANAGED, true));
    }
    let once = vec![format!("task.run:{MANAGED}")];
    assert_eq!(tcode.run_lines(), once, "{:?}", tcode.log());
}

/// Why: #13648 (e) — the run finished in the handoff's project, never
/// tcode's boot one. Reads, finish ticks and replays after each of three
/// restarts add no run and create nothing; a read reports the state
/// unavailable, so no finished turn posts.
/// Test: itself.
#[tokio::test]
async fn reads_of_a_run_finished_in_another_project_add_no_run() {
    let (_root, _project, home) = project_home();
    seed_unknown(&home).await;
    let tcode = FakeTcode::spawn().await;
    run(&home, &tcode.client()).await.expect("dispatched");
    assert_eq!(tcode.runs(), 1, "{:?}", tcode.log());
    let in_boot = tcode.with(|s| {
        let boot = s.stores.get(&s.boot);
        boot.is_some_and(|st| st.contains_key(MANAGED))
    });
    assert!(!in_boot, "the run is stored in the handoff's project only");

    let key = StatusQuery::Key(KEY.into());
    let poster = CountingPoster::default();
    let reader = TcFinishReader::at(tcode.daemon.socket());
    let creates = tcode.creates();
    for _ in 0..3 {
        tcode.restart();
        let report = read(&home, &tcode, &key).await;
        // See #13658: a cross-project read after a restart needs session.status with a project
        assert!(is_state_unavailable(&report), "{report:?}");
        assert!(!render_result(&report).contains("done:"), "{report:?}");
        notify_home(&home, &reader, &poster).await;
        let replay = run(&home, &tcode.client()).await.expect("replayed");
        assert!(replay.replayed, "nothing sent");
    }
    let posts = poster.posts.lock().expect("posts").clone();
    assert!(
        posts.is_empty(),
        "the tick cannot read it either: {posts:?}"
    );
    assert_eq!(tcode.creates(), creates, "reads create nothing");
    assert_eq!(tcode.runs(), 1, "0 new runs: {:?}", tcode.log());
    assert_eq!(tcode.records(MANAGED), (1, 1), "{:?}", tcode.log());
}

/// Why: #13648 (f) — five reads of the same missing managed id, two of them
/// after a restart, leave no record of it in tcode: no mint, in no store.
/// Test: itself.
#[tokio::test]
async fn repeated_reads_of_a_missing_managed_id_leave_no_record() {
    for (dispatched, exit) in SHAPES {
        let (_root, _project, home) = project_home();
        seed_shape(&home, dispatched).await;
        let tcode = FakeTcode::spawn().await;
        let key = StatusQuery::Key(KEY.into());
        for restart in [false, false, true, false, true] {
            if restart {
                tcode.restart();
            }
            assert_empty_read(&read(&home, &tcode, &key).await, &tcode, exit);
        }
        assert_eq!(tcode.records(MANAGED), (0, 0), "{:?}", tcode.log());
    }
}
