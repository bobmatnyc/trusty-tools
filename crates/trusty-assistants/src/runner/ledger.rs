//! Persistent jobs for the local assistant runner. A claim commits before dispatch.
//! A crash after claim can mean the worker already wrote to an external system:
//! only unclaimed work goes back to the dispatcher on restart.
use std::fs::{File, OpenOptions};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params, types::Type};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ask::daemon::{AskReply, AskRequest};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JobState {
    Pending,
    Running,
    Completed,
    NeedsReconciliation,
    Cancelled,
    Abandoned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub(crate) enum Work {
    Ask(AskRequest),
    Handoff { key: String },
}

#[derive(Debug, Clone)]
pub(crate) struct Job {
    pub id: String,
    pub assistant: String,
    pub work: Work,
    pub parent_job_id: Option<String>,
    pub state: JobState,
    pub reply: Option<AskReply>,
}

pub(crate) struct Ledger {
    db: Connection,
    // Held until the connection closes; another runner must never recover our active jobs.
    _lease: File,
}

fn decode<T: serde::de::DeserializeOwned>(text: &str, column: usize) -> rusqlite::Result<T> {
    serde_json::from_str(text).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, Box::new(error))
    })
}

impl Job {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            assistant: row.get(1)?,
            work: decode(&row.get::<_, String>(2)?, 2)?,
            parent_job_id: row.get(3)?,
            state: decode(&row.get::<_, String>(4)?, 4)?,
            reply: row
                .get::<_, Option<String>>(5)?
                .map(|v| decode(&v, 5))
                .transpose()?,
        })
    }
}

const JOB_COLUMNS: &str = "id, assistant, work, parent, json_quote(state), reply";

fn check_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control),
        "invalid runner job ID"
    );
    Ok(())
}

impl Ledger {
    pub fn open(data_dir: &Path) -> Result<Self> {
        let dir = data_dir.join("runner-jobs");
        trusty_common::private_dir::ensure_private_dir(&dir, 0o700)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let lease = options.open(dir.join("runner.lock"))?;
        lease
            .try_lock()
            .context("another process owns the runner job ledger")?;
        let path = dir.join("jobs.sqlite3");
        // Create with mode 0600 before SQLite opens the file and its sidecars.
        drop(options.open(&path)?);
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS jobs (
                 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
                 assistant TEXT NOT NULL, work TEXT NOT NULL,
                 parent TEXT REFERENCES jobs(id),
                 state TEXT NOT NULL CHECK(state IN
                   ('pending','running','completed','needs_reconciliation','cancelled','abandoned')),
                 reply TEXT,
                 CHECK((state = 'completed') = (reply IS NOT NULL))
             );
             CREATE INDEX IF NOT EXISTS jobs_schedule ON jobs(state, seq);
             CREATE INDEX IF NOT EXISTS jobs_assistant ON jobs(assistant, state, seq);
             UPDATE jobs SET state = 'needs_reconciliation' WHERE state = 'running';",
        )?;
        Ok(Self { db, _lease: lease })
    }

    pub fn submit(
        &mut self,
        assistant: &str,
        request: &AskRequest,
        job_id: Option<&str>,
        parent_job_id: Option<&str>,
    ) -> Result<Job> {
        self.enqueue(assistant, Work::Ask(request.clone()), job_id, parent_job_id)
    }

    pub fn submit_handoff(
        &mut self,
        assistant: &str,
        key: &str,
        job_id: Option<&str>,
        parent_job_id: Option<&str>,
    ) -> Result<Job> {
        check_id(key)?;
        self.enqueue(
            assistant,
            Work::Handoff {
                key: key.to_owned(),
            },
            job_id,
            parent_job_id,
        )
    }

    fn enqueue(
        &mut self,
        assistant: &str,
        work: Work,
        job_id: Option<&str>,
        parent_job_id: Option<&str>,
    ) -> Result<Job> {
        let id = job_id
            .map(str::to_owned)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        check_id(&id)?;
        if let Some(parent) = parent_job_id {
            check_id(parent)?;
            ensure!(id != parent, "a runner job cannot be its own parent");
        }
        if let Some(existing) = self.get(&id)? {
            // Origin, UI and all routing fields participate in identity. A replay cannot
            // change the acting assistant or turn a non-owner turn into an owner turn.
            ensure!(
                existing.assistant == assistant
                    && existing.work == work
                    && existing.parent_job_id.as_deref() == parent_job_id,
                "runner job ID already used for a different request"
            );
            return Ok(existing);
        }
        self.db.execute(
            "INSERT INTO jobs(id, assistant, work, parent, state) VALUES (?1,?2,?3,?4,'pending')",
            params![id, assistant, serde_json::to_string(&work)?, parent_job_id],
        )?;
        Ok(Job {
            id,
            assistant: assistant.to_owned(),
            work,
            parent_job_id: parent_job_id.map(str::to_owned),
            state: JobState::Pending,
            reply: None,
        })
    }

    pub fn get(&self, id: &str) -> Result<Option<Job>> {
        Ok(self
            .db
            .query_row(
                &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id=?1"),
                [id],
                Job::from_row,
            )
            .optional()?)
    }

    /// Bounded operator inspection; queue processing uses FIFO pending_heads() independently.
    pub fn recent(&self) -> Result<Vec<Job>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs ORDER BY seq DESC LIMIT 100"
        ))?;
        Ok(stmt
            .query_map([], Job::from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Oldest pending job from each assistant. Returning a later interactive job while
    /// its older scheduled turn waits for capacity would repeatedly fail the FIFO claim.
    pub fn pending_heads(&self) -> Result<Vec<Job>> {
        let mut stmt = self.db.prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs WHERE seq IN
             (SELECT min(seq) FROM jobs WHERE state='pending' GROUP BY assistant)
             ORDER BY seq"
        ))?;
        Ok(stmt
            .query_map([], Job::from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Each backing assistant has one log writer. Different assistants can run concurrently.
    pub fn claim(&mut self, id: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE jobs SET state='running' WHERE id=?1 AND state='pending'
             AND NOT EXISTS (SELECT 1 FROM jobs AS other WHERE other.assistant=jobs.assistant
                AND (other.state='running' OR (other.state='pending' AND other.seq<jobs.seq)))",
            [id],
        )? == 1)
    }

    pub fn finish(&mut self, id: &str, reply: &AskReply) -> Result<()> {
        ensure!(
            self.db.execute(
                "UPDATE jobs SET state='completed', reply=?2 WHERE id=?1 AND state='running'",
                params![id, serde_json::to_string(reply)?],
            )? == 1,
            "cannot finish an unclaimed runner job"
        );
        Ok(())
    }

    pub fn interrupt(&mut self, id: &str) -> Result<()> {
        self.db.execute(
            "UPDATE jobs SET state='needs_reconciliation' WHERE id=?1 AND state='running'",
            [id],
        )?;
        Ok(())
    }

    /// Acknowledges that an interrupted job will never be retried. No side effect is undone.
    pub fn abandon_uncertain(&mut self, id: &str) -> Result<()> {
        ensure!(
            self.db.execute(
                "UPDATE jobs SET state='abandoned' WHERE id=?1 AND state='needs_reconciliation'",
                [id],
            )? == 1,
            "only a job needing reconciliation can be abandoned"
        );
        Ok(())
    }

    pub fn cancel_pending(&mut self, id: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE jobs SET state='cancelled' WHERE id=?1 AND state='pending'",
            [id],
        )? == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::AskOrigin;
    use crate::ask::daemon::ReplyOutcome;
    use serde_json::json;

    fn ask() -> AskRequest {
        serde_json::from_value(json!({"protocol": 2, "question":"hello", "thread_key":"thread"}))
            .unwrap()
    }

    fn answered() -> AskReply {
        AskReply {
            protocol: 2,
            daemon_pid: 3,
            outcome: ReplyOutcome::Answer {
                answer: "done".into(),
            },
        }
    }

    #[test]
    fn restart_recovers_only_unclaimed_work_and_preserves_reply() {
        let dir = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::open(dir.path()).unwrap();
        let request = ask();
        let first = ledger
            .submit("researcher", &request, Some("r"), None)
            .unwrap();
        let next = ledger
            .submit("researcher", &request, Some("r2"), None)
            .unwrap();
        let other = ledger
            .submit("izzie", &request, Some("i"), Some("r"))
            .unwrap();
        assert_eq!(
            ledger
                .pending_heads()
                .unwrap()
                .iter()
                .map(|j| j.id.as_str())
                .collect::<Vec<_>>(),
            ["r", "i"]
        );
        assert!(!ledger.claim(&next.id).unwrap());
        assert!(ledger.claim(&first.id).unwrap());
        assert!(!ledger.claim(&next.id).unwrap());
        assert!(ledger.claim(&other.id).unwrap());
        ledger.finish(&other.id, &answered()).unwrap();
        assert!(
            Ledger::open(dir.path()).is_err(),
            "a second opener could recover active jobs"
        );
        drop(ledger);

        let mut ledger = Ledger::open(dir.path()).unwrap();
        let pending = ledger.pending_heads().unwrap();
        assert_eq!(
            pending.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
            ["r2"]
        );
        // Resubmitting the same claimed request after a crash cannot silently replay a write.
        let uncertain = ledger
            .submit("researcher", &request, Some("r"), None)
            .unwrap();
        assert_eq!(uncertain.state, JobState::NeedsReconciliation);
        assert!(!ledger.claim("r").unwrap());
        assert!(ledger.abandon_uncertain("i").is_err());
        ledger.abandon_uncertain("r").unwrap();
        assert_eq!(ledger.get("r").unwrap().unwrap().state, JobState::Abandoned);
        assert!(!ledger.claim("r").unwrap());
        let completed = ledger
            .submit("izzie", &request, Some("i"), Some("r"))
            .unwrap();
        assert_eq!(completed.reply, Some(answered()));
        assert_eq!(completed.parent_job_id.as_deref(), Some("r"));
        assert!(!ledger.claim("i").unwrap());
        assert!(ledger.claim("r2").unwrap());
        ledger.interrupt("r2").unwrap();
        assert_eq!(
            ledger.get("r2").unwrap().unwrap().state,
            JobState::NeedsReconciliation
        );
        ledger.interrupt("i").unwrap();
        assert_eq!(ledger.get("i").unwrap().unwrap().state, JobState::Completed);
    }

    // The parent runs this exact test in a child to leave WAL pages open and a claim
    // without a completion. Running the test directly does not touch another ledger.
    #[test]
    fn crash_after_external_write() {
        let Some(path) = std::env::var_os("TA_RUNNER_TEST_CRASH_DIRECTORY") else {
            return;
        };
        let dir = Path::new(&path);
        let mut ledger = Ledger::open(dir).unwrap();
        ledger
            .submit("writing", &ask(), Some("write-once"), None)
            .unwrap();
        assert!(ledger.claim("write-once").unwrap());
        let mut external = OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join("written"))
            .unwrap();
        std::io::Write::write_all(&mut external, b"write\n").unwrap();
        external.sync_all().unwrap();
        // Skip destructors, like a process killed between the action and acknowledgement.
        std::process::exit(77);
    }

    #[test]
    fn unacknowledged_external_write_is_not_repeated_after_abrupt_exit() {
        let dir = tempfile::tempdir().unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(
                concat!(module_path!(), "::crash_after_external_write")
                    .split_once("::")
                    .unwrap()
                    .1,
            )
            .env("TA_RUNNER_TEST_CRASH_DIRECTORY", dir.path())
            .status()
            .unwrap();
        assert_eq!(child.code(), Some(77));
        let mut ledger = Ledger::open(dir.path()).unwrap();
        let job = ledger
            .submit("writing", &ask(), Some("write-once"), None)
            .unwrap();
        assert_eq!(job.state, JobState::NeedsReconciliation);
        assert!(ledger.pending_heads().unwrap().is_empty());
        assert!(!ledger.claim("write-once").unwrap());
        assert_eq!(
            std::fs::read(dir.path().join("written")).unwrap(),
            b"write\n"
        );
    }

    #[test]
    fn idempotency_cannot_replace_origin_assistant_parent_or_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut ledger = Ledger::open(dir.path()).unwrap();
        let req = ask();
        ledger.submit("a", &req, Some("p"), None).unwrap();
        ledger.submit("b", &req, Some("child"), Some("p")).unwrap();
        let owner_req = AskRequest {
            origin: Some(AskOrigin::Cli),
            ..req.clone()
        };
        assert!(
            ledger
                .submit("b", &owner_req, Some("child"), Some("p"))
                .is_err()
        );
        assert!(ledger.submit("a", &req, Some("child"), Some("p")).is_err());
        assert!(ledger.submit("b", &req, Some("child"), None).is_err());
        assert!(
            ledger
                .submit_handoff("b", "h1", Some("child"), Some("p"))
                .is_err()
        );
        assert!(
            ledger
                .submit("a", &req, Some("new"), Some("missing-parent"))
                .is_err()
        );
        let handoff = ledger
            .submit_handoff("b", "h1", Some("approved"), Some("p"))
            .unwrap();
        assert_eq!(
            handoff.work,
            Work::Handoff {
                key: "h1".to_owned()
            }
        );
        assert!(ledger.cancel_pending(&handoff.id).unwrap());
        assert!(!ledger.claim(&handoff.id).unwrap());
        let duplicate = ledger
            .submit_handoff("b", "h1", Some("approved"), Some("p"))
            .unwrap();
        assert_eq!(duplicate.state, JobState::Cancelled);
        assert_eq!(ledger.get("child").unwrap().unwrap().work, Work::Ask(req));
    }
}
