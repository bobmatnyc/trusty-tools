//! Test doubles for the scope engine (#14699): a process table, a binding
//! source and an in-memory audit.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use trusty_secrets::ancestry::{ProcessError, ProcessTable, StartTime};

use super::{
    Access, AuditRecord, AuditSink, BindingAnswer, BindingError, BindingSource, ChainLink,
    GrantAnswer,
};

/// One fake process.
#[derive(Debug, Clone)]
pub(crate) struct Proc {
    pub(crate) parent: u32,
    pub(crate) start_us: u64,
    pub(crate) exe: PathBuf,
}

/// A process table the test writes.
#[derive(Default)]
pub(crate) struct FakeProcs {
    pub(crate) procs: HashMap<u32, Proc>,
    /// Pids whose start time reads differently on every read.
    pub(crate) flapping: HashSet<u32>,
    reads: AtomicUsize,
    /// Calls to cwd, argv or comm, which scope must never make.
    pub(crate) forbidden: AtomicUsize,
    /// Pids whose agent check reads as unreadable (#14843).
    pub(crate) agent_unreadable: HashSet<u32>,
}

impl FakeProcs {
    /// `(pid, parent, start_us, exe)` rows.
    pub(crate) fn with(rows: &[(u32, u32, u64, &str)]) -> Self {
        let procs = rows
            .iter()
            .map(|(pid, parent, start_us, exe)| {
                let proc = Proc {
                    parent: *parent,
                    start_us: *start_us,
                    exe: PathBuf::from(exe),
                };
                (*pid, proc)
            })
            .collect();
        Self {
            procs,
            ..Self::default()
        }
    }

    fn get(&self, pid: u32) -> Result<&Proc, ProcessError> {
        self.procs.get(&pid).ok_or(ProcessError::Unreadable { pid })
    }
}

impl ProcessTable for FakeProcs {
    fn parent(&self, pid: u32) -> Result<u32, ProcessError> {
        Ok(self.get(pid)?.parent)
    }

    fn start_time(&self, pid: u32) -> Result<StartTime, ProcessError> {
        self.start_unix_micros(pid).map(StartTime::from_raw)
    }

    fn start_unix_micros(&self, pid: u32) -> Result<u64, ProcessError> {
        let start = self.get(pid)?.start_us;
        if self.flapping.contains(&pid) {
            let n = self.reads.fetch_add(1, Ordering::SeqCst) as u64;
            return Ok(start + n);
        }
        Ok(start)
    }

    fn executable(&self, pid: u32) -> Result<PathBuf, ProcessError> {
        Ok(self.get(pid)?.exe.clone())
    }

    /// Claude Code is an executable named `claude` (#14843).
    fn is_agent(&self, pid: u32) -> Result<bool, ProcessError> {
        let proc = self.get(pid)?;
        if self.agent_unreadable.contains(&pid) {
            return Err(ProcessError::Unreadable { pid });
        }
        Ok(proc.exe.file_name().is_some_and(|name| name == "claude"))
    }

    fn cwd(&self, pid: u32) -> Result<PathBuf, ProcessError> {
        self.forbidden.fetch_add(1, Ordering::SeqCst);
        Err(ProcessError::Unreadable { pid })
    }

    fn argv(&self, pid: u32) -> Result<Vec<String>, ProcessError> {
        self.forbidden.fetch_add(1, Ordering::SeqCst);
        Err(ProcessError::Unreadable { pid })
    }
}

/// A tm stand-in: session roots by (pid, start), grants by session.
#[derive(Default)]
pub(crate) struct FakeSource {
    /// root -> (session_id, palace_id).
    pub(crate) roots: HashMap<ChainLink, (String, String)>,
    /// (session_id, palace_id, verb) -> grant_id.
    pub(crate) grants: HashMap<(String, String, Access), String>,
    /// When set, every lookup fails this way.
    pub(crate) failure: Option<BindingError>,
    /// When set, a bound answer names this root instead of the real one.
    pub(crate) lie_root: Option<ChainLink>,
    pub(crate) lookups: AtomicUsize,
}

#[async_trait]
impl BindingSource for FakeSource {
    async fn binding_lookup(&self, chain: &[ChainLink]) -> Result<BindingAnswer, BindingError> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        let Some((link, (session, palace))) = chain
            .iter()
            .find_map(|link| self.roots.get(link).map(|b| (link, b)))
        else {
            return Ok(BindingAnswer::default());
        };
        let root = self.lie_root.unwrap_or(*link);
        Ok(BindingAnswer {
            bound: true,
            root_pid: Some(root.pid),
            root_start_time_us: Some(root.start_time_us),
            session_id: Some(session.clone()),
            session_kind: Some("pm".into()),
            palace_id: Some(palace.clone()),
            rebound: false,
        })
    }

    async fn grant_check(
        &self,
        session_id: &str,
        palace_id: &str,
        verb: Access,
    ) -> Result<GrantAnswer, BindingError> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        let key = (session_id.to_string(), palace_id.to_string(), verb);
        Ok(match self.grants.get(&key) {
            Some(id) => GrantAnswer {
                allowed: true,
                grant_id: Some(id.clone()),
            },
            None => GrantAnswer::default(),
        })
    }
}

/// Audit records kept in memory.
#[derive(Default)]
pub(crate) struct MemAudit {
    pub(crate) records: parking_lot::Mutex<Vec<AuditRecord>>,
}

impl AuditSink for MemAudit {
    fn record(&self, record: &AuditRecord) {
        self.records.lock().push(record.clone());
    }
}

impl MemAudit {
    pub(crate) fn take(&self) -> Vec<AuditRecord> {
        std::mem::take(&mut *self.records.lock())
    }
}
