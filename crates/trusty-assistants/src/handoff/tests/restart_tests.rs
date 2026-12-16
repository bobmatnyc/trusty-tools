//! #13648: a tc handoff across a tcode restart, against a socket-level fake
//! tcode with TWO durable stores.
//!
//! Why: after a restart tcode restores `session.status` only from its BOOT
//! project's store, while `task.run` and `session.create` look a managed id
//! up in the REQUEST's project. With the handoff's `project_dir` ≠ the boot
//! project, a read by `session.status` alone misses a finished session and
//! a replay would start a second run.
//! What: [`FakeTcode`] answers `session.status`, `session.create` and
//! `task.run` on a real socket (`crate::uds_mock`), so the real `UdsTc`,
//! `LiveTargets` and `TcFinishReader` run unchanged.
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
use super::{FakeArchitect, FakeTm, home};
use crate::ask::threads::ThreadRef;
use crate::assistants::AssistantHome;
use crate::uds_mock::{self, MockMemoryDaemon, RpcError};

const TASK: &str = "build it";
const KEY: &str = "k1";
const MANAGED: &str = "3f2a4c1e-8b7d-4e5f-9a0b-1c2d3e4f5a6b";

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
    fn persist(&mut self, project: &Path, session: &Value) {
        let id = session["id"].as_str().unwrap_or_default().to_string();
        self.live.insert(id.clone(), session.clone());
        self.stores
            .entry(project.to_path_buf())
            .or_default()
            .insert(id, session.clone());
    }

    /// `lookup_managed`: live, else the REQUEST project's store (restored).
    fn lookup(&mut self, id: &str, project: &Path) -> Option<Value> {
        if let Some(s) = self.live.get(id) {
            return Some(s.clone());
        }
        let found = self.stores.get(project)?.get(id)?.clone();
        self.live.insert(id.to_string(), found.clone());
        Some(found)
    }

    fn call(&mut self, method: &str, p: &Value) -> Result<Value, RpcError> {
        let id = p["session_id"]
            .as_str()
            .or_else(|| p["managed_session_id"].as_str())
            .unwrap_or("-")
            .to_string();
        let project = PathBuf::from(p["project"].as_str().unwrap_or_default());
        self.log.push(format!("{method}:{id}"));
        match method {
            // tcode restores a `session.*` id from its BOOT project only.
            "session.status" => {
                if let Some(code) = self.status_error {
                    return Err(RpcError::new(code, "method not found"));
                }
                let boot = self.boot.clone();
                self.lookup(&id, &boot)
                    .ok_or_else(|| RpcError::new(-32007, "session_not_found"))
            }
            "session.create" => {
                assert_eq!(p["delegate"], json!(true), "task.run's delegating shape");
                assert_eq!(p["task"], json!(TASK));
                if let Some(found) = self.lookup(&id, &project) {
                    return Ok(found);
                }
                let minted = json!({"id": id, "status": "created", "no_delegate": false});
                *self.minted.entry(id.clone()).or_default() += 1;
                self.persist(&project, &minted);
                Ok(minted)
            }
            "task.run" => {
                let mut session = self
                    .lookup(&id, &project)
                    .unwrap_or_else(|| json!({"id": id, "no_delegate": false}));
                session["status"] = json!("finished");
                session["result"] = json!({"summary": format!("done: {TASK}")});
                self.persist(&project, &session);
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

/// `home` with its `project_dir` at a fresh directory, never tcode's boot one.
fn project_home() -> (tempfile::TempDir, tempfile::TempDir, AssistantHome) {
    let (root, home) = home();
    let project = tempfile::tempdir().expect("project");
    let body = format!(
        "id = \"assistant\"\nproject_dir = \"{}\"\n",
        project.path().display()
    );
    std::fs::write(home.config_path(), body).expect("config");
    (root, project, home)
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
/// second run; the tick posts one finished turn; `--result` reads it.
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
    let query = StatusQuery::Key(KEY.into());
    let report = status(&home, &query, &tcode.reader())
        .await
        .expect("status");
    assert_eq!(render_result(&report), "done: build it\n");
    assert!(!has_no_result(&report) && !is_state_unavailable(&report));
    assert_eq!(tcode.runs(), 1, "a read never runs: {:?}", tcode.log());
}

/// Why: #13648 critic HIGH (ii) — no record anywhere. A status read leaves
/// one empty `created` session, reports the state unknown to tcode and
/// sends nothing more; the replay then runs once under the same id.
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
    assert_eq!(tcode.log(), vec![st.clone(), cr.clone()]);

    let replay = run(&home, &tcode.client()).await.expect("dispatched");
    assert_eq!((replay.handle.as_str(), replay.replayed), (MANAGED, false));
    let run_line = format!("task.run:{MANAGED}");
    assert_eq!(tcode.log(), vec![st.clone(), cr, st, run_line]);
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

/// A read of the empty session: no run, the state unavailable, `--result`
/// exits `exit`, and nothing reads as completed.
fn assert_empty_read(report: &StatusReport, tcode: &FakeTcode, exit: u8) {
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

/// Why: #13648 (b) — the same read after a tcode restart, both before the
/// empty session exists and once it sits in the handoff's project only.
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

/// Why: #13648 (c) — the empty `created` session a read leaves is never a
/// completed run: later reads, with and without a restart, and the finish
/// tick give no `done:` result and no finished status.
/// Test: itself.
#[tokio::test]
async fn an_empty_created_session_never_reads_as_completed() {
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
    let seen = (direct.state.as_deref(), direct.finished);
    assert_eq!(seen, (Some("created"), Some(false)), "{direct:?}");
    assert_eq!(render_result(&direct), "not finished\nstate: created\n");
    let posts = poster.posts.lock().expect("posts").clone();
    assert!(posts.is_empty(), "no finished turn: {posts:?}");
    assert_eq!(tcode.runs(), 0, "{:?}", tcode.log());
}

/// Why: #13648 (d) — after reads left the empty session, an allowed retry
/// of the `outcome_unknown` key runs exactly once, under the original
/// managed id; later replays, across a restart, send nothing.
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
    for restart in [false, true] {
        if restart {
            tcode.restart();
        }
        let again = run(&home, &tcode.client()).await.expect("replayed");
        assert_eq!((again.handle.as_str(), again.replayed), (MANAGED, true));
    }
    let done = read(&home, &tcode, &key).await;
    assert_eq!(render_result(&done), "done: build it\n");
    assert_eq!(result_exit(&done), 0, "{done:?}");
    let once = vec![format!("task.run:{MANAGED}")];
    assert_eq!(tcode.run_lines(), once, "{:?}", tcode.log());
}

/// Why: #13648 (e) — the run finished in the handoff's project, never
/// tcode's boot one. Reads, finish ticks and replays after each of three
/// restarts add no run, and the finished turn posts once.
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
    for _ in 0..3 {
        tcode.restart();
        let report = read(&home, &tcode, &key).await;
        assert_eq!(render_result(&report), "done: build it\n");
        notify_home(&home, &reader, &poster).await;
        let replay = run(&home, &tcode.client()).await.expect("replayed");
        assert!(replay.replayed, "nothing sent");
    }
    let posts = poster.posts.lock().expect("posts").clone();
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert_eq!(tcode.runs(), 1, "0 new runs: {:?}", tcode.log());
    assert_eq!(tcode.records(MANAGED), (1, 1), "{:?}", tcode.log());
}

/// Why: #13648 (f) — five reads of the same missing managed id, two of them
/// after a restart, leave exactly one record for it in tcode: one mint, in
/// one store.
/// Test: itself.
#[tokio::test]
async fn repeated_reads_of_a_missing_managed_id_leave_one_record() {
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
        assert_eq!(tcode.records(MANAGED), (1, 1), "{:?}", tcode.log());
    }
}
