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
    LiveTargets, StatusQuery, has_no_result, is_state_unavailable, render_result, status,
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
            result: Outcome::OutcomeUnknown {
                error: "tcode task.run: reply lost".into(),
            },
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
