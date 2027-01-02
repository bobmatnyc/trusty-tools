//! Tests for the spawn, resume and stop hooks of `crate::scope` (#14699).

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use trusty_secrets::ancestry::{OsProcessTable, ProcessError, ProcessTable, StartTime};

use tempfile::TempDir;

use crate::scope::ops::{self, Liveness, ScopeEnv};
use crate::scope::registry::IssueRequest;
use crate::scope::wire::{ChainEntry, LookupParams};
use crate::scope::{Binding, Root, ScopeRegistry, ScopeSessionKind, Verb};
use crate::session_manager::tests::{make_active_test_record, make_manager};
use crate::session_manager::{
    ManagedSessionId, ManagedSessionState, SessionManager, SessionRecord,
};

/// A process table that knows one pid and its start time, raw and in Unix
/// microseconds alike (the macOS shape).
struct OneProc(u32, u64);

impl ProcessTable for OneProc {
    fn parent(&self, pid: u32) -> Result<u32, ProcessError> {
        Err(ProcessError::Unreadable { pid })
    }
    fn start_time(&self, pid: u32) -> Result<StartTime, ProcessError> {
        if pid == self.0 {
            Ok(StartTime::from_raw(self.1))
        } else {
            Err(ProcessError::Unreadable { pid })
        }
    }
    fn start_unix_micros(&self, pid: u32) -> Result<u64, ProcessError> {
        if pid == self.0 {
            Ok(self.1)
        } else {
            Err(ProcessError::StartTimeUnreadable { pid })
        }
    }
}

/// A [`ScopeEnv`] over a real manager (its registry and its store) and the
/// process table the lookup reads (#14699).
struct MgrEnv(Arc<SessionManager>, OneProc);

impl ScopeEnv for MgrEnv {
    fn registry(&self) -> &ScopeRegistry {
        self.0.scope()
    }
    fn table(&self) -> &dyn ProcessTable {
        &self.1
    }
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
    async fn liveness(&self, session: &ManagedSessionId) -> Liveness {
        match self.0.get(session).await {
            Ok(r)
                if matches!(
                    r.state,
                    ManagedSessionState::Active | ManagedSessionState::Provisioning
                ) =>
            {
                Liveness::Live
            }
            Ok(_) => Liveness::Ended,
            Err(_) => Liveness::Unknown,
        }
    }
}

/// Takes `TRUSTY_MEMORY_PALACE` out of the environment until it drops.
struct NoPalaceEnv(Option<std::ffi::OsString>);

impl NoPalaceEnv {
    fn take() -> Self {
        let prev = std::env::var_os(trusty_common::PALACE_OVERRIDE_ENV);
        // SAFETY: every user is `#[serial]`, so no thread races the change.
        unsafe { std::env::remove_var(trusty_common::PALACE_OVERRIDE_ENV) };
        Self(prev)
    }
}

impl Drop for NoPalaceEnv {
    fn drop(&mut self) {
        if let Some(prev) = self.0.take() {
            // SAFETY: as in `take`.
            unsafe { std::env::set_var(trusty_common::PALACE_OVERRIDE_ENV, prev) };
        }
    }
}

fn pin(dir: &Path, palace: &str) {
    let tt = dir.join(".trusty-tools");
    std::fs::create_dir_all(&tt).unwrap();
    std::fs::write(
        tt.join("trusty-memory.yaml"),
        format!("schema_version: 1\npalace: {palace}\n"),
    )
    .unwrap();
}

fn resolve(dir: &Path) -> Option<String> {
    crate::core::session_launch::resolve_palace_slug(dir, None)
}

/// A recorded, bound session at `project`, pane `%1` with pid 4100, and
/// the manager's data dir.
async fn bound_session(project: &Path) -> (Arc<SessionManager>, SessionRecord, Binding, TempDir) {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager(&dir).await;
    let mut record = make_active_test_record("tm-scope", "t", &project.to_string_lossy());
    record.cwd = project.to_path_buf();
    record.pane_id = Some("%1".into());
    mgr.store
        .write()
        .await
        .upsert(record.clone())
        .await
        .unwrap();
    *fake.pane_pid_override.lock().unwrap() = Some(4100);
    let binding = mgr
        .scope_register_spawned_with(fake.as_ref(), &record, &OneProc(4100, 77), &|d, _| {
            resolve(d)
        })
        .expect("registered");
    (Arc::new(mgr), record, binding, dir)
}

#[tokio::test]
#[serial_test::serial]
async fn spawn_registers_the_pane_root_and_the_spawn_time_palace() {
    let _env = NoPalaceEnv::take();
    let project = crate::test_support::hermetic_temp_dir();
    pin(project.path(), "palace-a");
    let (mgr, record, binding, _dir) = bound_session(project.path()).await;
    assert_eq!(binding.palace_id, "palace-a");
    assert_eq!(binding.kind, ScopeSessionKind::Pm);
    assert_eq!(
        binding.root,
        Root {
            pid: 4100,
            start: StartTime::from_raw(77)
        }
    );

    // The agent rewrites the pin, adds a git remote, and moves the record's cwd.
    pin(project.path(), "palace-b");
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(project.path())
        .status()
        .is_ok_and(|s| s.success())
        && std::process::Command::new("git")
            .args(["remote", "add", "origin", "https://example.com/other/b.git"])
            .current_dir(project.path())
            .status()
            .is_ok_and(|s| s.success());
    assert_eq!(
        resolve(project.path()).as_deref(),
        Some("palace-b"),
        "the tree now says B"
    );
    if git {
        std::fs::remove_dir_all(project.path().join(".trusty-tools")).unwrap();
        assert_eq!(
            resolve(project.path()).as_deref(),
            Some("other-b"),
            "the remote now says B"
        );
    }
    let mut moved = record.clone();
    moved.cwd = std::env::temp_dir();
    mgr.store.write().await.upsert(moved).await.unwrap();

    let env = MgrEnv(Arc::clone(&mgr), OneProc(4100, 77));
    let got = ops::binding_lookup(
        &env,
        LookupParams {
            chain: vec![ChainEntry {
                pid: 4100,
                start_time_us: 77,
            }],
        },
    )
    .await;
    assert_eq!(
        got.palace_id.as_deref(),
        Some("palace-a"),
        "the spawn-time palace stands"
    );
    assert_eq!(got.session_id, Some(record.id.to_string()));
}

#[tokio::test]
async fn spawn_without_a_readable_pane_pid_leaves_the_session_unbound() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager(&dir).await;
    let mut record = make_active_test_record("tm-unbound", "t", "/tmp");
    let palace = |_: &Path, _: Option<&str>| Some("palace-a".to_owned());
    // No pane id.
    assert!(
        mgr.scope_register_spawned_with(fake.as_ref(), &record, &OneProc(1, 1), &palace)
            .is_err()
    );
    // A pane whose pid cannot be read.
    record.pane_id = Some("%1".into());
    assert!(
        mgr.scope_register_spawned_with(fake.as_ref(), &record, &OneProc(1, 1), &palace)
            .is_err()
    );
    // A pid the process table cannot read.
    *fake.pane_pid_override.lock().unwrap() = Some(4200);
    assert!(
        mgr.scope_register_spawned_with(fake.as_ref(), &record, &OneProc(1, 1), &palace)
            .is_err()
    );
    // No palace resolves.
    let none = |_: &Path, _: Option<&str>| None;
    assert!(
        mgr.scope_register_spawned_with(fake.as_ref(), &record, &OneProc(4200, 1), &none)
            .is_err()
    );
    assert!(mgr.scope().binding(&record.id).is_none());
}

#[tokio::test]
async fn resume_moves_the_root_and_keeps_the_spawn_palace() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager(&dir).await;
    let mut record = make_active_test_record("tm-resume", "t", "/tmp");
    record.pane_id = Some("%1".into());
    *fake.pane_pid_override.lock().unwrap() = Some(4300);
    let a = |_: &Path, _: Option<&str>| Some("palace-a".to_owned());
    mgr.scope_register_spawned_with(fake.as_ref(), &record, &OneProc(4300, 5), &a)
        .unwrap();
    *fake.pane_pid_override.lock().unwrap() = Some(4301);
    mgr.scope_rebind_resumed_with(fake.as_ref(), &record, &OneProc(4301, 6))
        .unwrap();
    let after = mgr.scope().binding(&record.id).unwrap();
    assert_eq!(
        after.root,
        Root {
            pid: 4301,
            start: StartTime::from_raw(6)
        }
    );
    assert_eq!(after.palace_id, "palace-a");
}

#[tokio::test]
async fn resume_of_a_session_never_bound_stays_unbound() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager(&dir).await;
    let mut record = make_active_test_record("tm-never", "t", "/tmp");
    record.pane_id = Some("%1".into());
    *fake.pane_pid_override.lock().unwrap() = Some(4400);
    assert!(
        mgr.scope_rebind_resumed_with(fake.as_ref(), &record, &OneProc(4400, 1))
            .is_err()
    );
    assert!(mgr.scope().binding(&record.id).is_none());
}

#[tokio::test]
#[serial_test::serial]
async fn create_registers_the_session_binding() {
    let _env = NoPalaceEnv::take();
    let dir = crate::test_support::hermetic_temp_dir();
    let workspace = crate::test_support::hermetic_temp_dir();
    pin(workspace.path(), "palace-a");
    let (mgr, fake) = make_manager(&dir).await;
    *fake.pane_id_override.lock().unwrap() = Some("%1".into());
    let me = std::process::id();
    *fake.pane_pid_override.lock().unwrap() = Some(me);
    let ws = Some(workspace.path().to_owned());
    let record = mgr
        .create("t".into(), ws.clone(), None, ws, None, None)
        .await
        .expect("create");
    let binding = mgr
        .scope()
        .binding(&record.id)
        .expect("create registers the session");
    assert_eq!(binding.palace_id, "palace-a");
    assert_eq!(binding.root.pid, me);
    assert_eq!(Ok(binding.root.start), OsProcessTable.start_time(me));
}

#[tokio::test]
async fn stop_drops_the_stopped_sessions_grants() {
    let dir = crate::test_support::hermetic_temp_dir();
    let workspace = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager(&dir).await;
    *fake.pane_id_override.lock().unwrap() = Some("%1".into());
    let ws = Some(workspace.path().to_owned());
    let record = mgr
        .create("t".into(), ws.clone(), None, ws, None, None)
        .await
        .expect("create");
    let grantee = Binding {
        session_id: record.id,
        kind: ScopeSessionKind::Pm,
        palace_id: "palace-g".into(),
        root: Root {
            pid: 4500,
            start: StartTime::from_raw(1),
        },
    };
    let issuer = Binding {
        session_id: ManagedSessionId::new(),
        kind: ScopeSessionKind::Pm,
        palace_id: "palace-i".into(),
        root: Root {
            pid: 4501,
            start: StartTime::from_raw(1),
        },
    };
    mgr.scope().register(grantee).unwrap();
    let req = IssueRequest {
        grantee: record.id.to_string(),
        palace_id: "palace-i".into(),
        verbs: vec!["read".into()],
        ttl_secs: 600,
    };
    let now = SystemTime::now();
    mgr.scope().issue(&issuer, &req, now).unwrap();
    assert!(
        mgr.scope()
            .check(&record.id, "palace-i", Verb::Read, now)
            .is_some()
    );

    mgr.stop(&record.id).await.expect("stop");
    assert!(
        mgr.scope()
            .check(&record.id, "palace-i", Verb::Read, now)
            .is_none(),
        "a stopped session's grants are dropped"
    );
}

#[tokio::test]
async fn a_worker_reservation_makes_the_binding_a_worker() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager(&dir).await;
    let mut record = make_active_test_record("tm-worker", "t", "/tmp");
    record.pane_id = Some("%1".into());
    mgr.store
        .write()
        .await
        .upsert(record.clone())
        .await
        .unwrap();
    *fake.pane_pid_override.lock().unwrap() = Some(4600);
    assert!(mgr.scope().reserve_worker(record.id));
    let palace = |_: &Path, _: Option<&str>| Some("palace-w".to_owned());
    let binding = mgr
        .scope_register_spawned_with(fake.as_ref(), &record, &OneProc(4600, 9), &palace)
        .expect("registered");
    assert_eq!(binding.kind, ScopeSessionKind::Worker);
    assert!(
        !mgr.scope().take_worker_reservation(&record.id),
        "registration consumed the reservation"
    );

    // The agent-writable record reads as a PM; the binding never consults it.
    let mut rewritten = record.clone();
    rewritten.task = "rewritten from inside the session".into();
    mgr.store.write().await.upsert(rewritten).await.unwrap();
    let from_record = ScopeSessionKind::of(record.kind, record.runtime);
    assert_eq!(from_record, ScopeSessionKind::Pm);
    let mgr = Arc::new(mgr);
    let env = MgrEnv(Arc::clone(&mgr), OneProc(4600, 9));
    let got = ops::binding_lookup(
        &env,
        LookupParams {
            chain: vec![ChainEntry {
                pid: 4600,
                start_time_us: 9,
            }],
        },
    )
    .await;
    assert_eq!(got.session_kind.as_deref(), Some("worker"));
    assert_eq!(got.palace_id.as_deref(), Some("palace-w"));

    // A resume moves the root and keeps the kind.
    *fake.pane_pid_override.lock().unwrap() = Some(4601);
    mgr.scope_rebind_resumed_with(fake.as_ref(), &record, &OneProc(4601, 10))
        .unwrap();
    assert_eq!(
        mgr.scope().binding(&record.id).unwrap().kind,
        ScopeSessionKind::Worker
    );
}

#[tokio::test]
async fn a_spawn_without_a_reservation_is_still_a_pm() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = make_manager(&dir).await;
    let mut record = make_active_test_record("tm-pm", "t", "/tmp");
    record.pane_id = Some("%1".into());
    *fake.pane_pid_override.lock().unwrap() = Some(4700);
    let other = ManagedSessionId::new();
    assert!(mgr.scope().reserve_worker(other));
    let palace = |_: &Path, _: Option<&str>| Some("palace-p".to_owned());
    let binding = mgr
        .scope_register_spawned_with(fake.as_ref(), &record, &OneProc(4700, 3), &palace)
        .expect("registered");
    assert_eq!(binding.kind, ScopeSessionKind::Pm, "the default is pm");
    assert!(
        mgr.scope().take_worker_reservation(&other),
        "another session's reservation is untouched"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn create_with_a_worker_reservation_binds_a_worker() {
    let _env = NoPalaceEnv::take();
    let dir = crate::test_support::hermetic_temp_dir();
    let workspace = crate::test_support::hermetic_temp_dir();
    pin(workspace.path(), "palace-w");
    let (mgr, fake) = make_manager(&dir).await;
    *fake.pane_id_override.lock().unwrap() = Some("%1".into());
    *fake.pane_pid_override.lock().unwrap() = Some(std::process::id());
    let id = ManagedSessionId::new();
    assert!(mgr.scope().reserve_worker(id));
    let ws = Some(workspace.path().to_owned());
    let record = mgr
        .create_with_id(
            id,
            "t".into(),
            ws.clone(),
            None,
            ws,
            None,
            None,
            crate::runtime::RuntimeKind::default(),
            false,
            false,
        )
        .await
        .expect("create");
    assert_eq!(record.kind, crate::session_manager::SessionKind::Ordinary);
    let binding = mgr.scope().binding(&id).expect("create registers");
    assert_eq!(binding.kind, ScopeSessionKind::Worker);
    assert_eq!(binding.palace_id, "palace-w");
    assert!(!mgr.scope().take_worker_reservation(&id));
}
