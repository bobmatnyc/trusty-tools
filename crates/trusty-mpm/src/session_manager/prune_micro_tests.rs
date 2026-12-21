//! The ephemeral auto-reap tears down a finished `tcode-micro` session (#13775).
//!
//! Why: every micro request starts a new session, and a finished run leaves
//! its tmux session at an idle shell, marked `Stopped`. Only the ephemeral
//! reap tears such a session down unattended. On the main checkout an
//! `Active` PM, or a dirty checkout, kept it forever, though decommission
//! removes nothing there; a session worktree keeps both guards.
//! What: builds each record the way its launch route does (`cwd` and
//! `workspace_path` both the checkout or both the worktree leaf,
//! `workspace_owned: false`, `ephemeral: false` from the request) through the
//! real `create_with_id`, on a real checkout pushed to a bare remote, marks
//! the micro record `Stopped` and older than the reap age, and runs the real
//! `reap_aged_ephemeral` over a fake tmux driver.
//! Test: this file IS the test module.

use std::path::Path;

use chrono::Utc;

use super::super::decommission::WORKTREE_SENTINEL_FILE;
use super::super::driver::ManagedTmuxDriver as _;
use super::super::manager::SessionManager;
use super::super::record::{ManagedSessionId, ManagedSessionState, SessionRecord};
use super::super::tests::{FAKE_SESSION_ID, FakeTmuxDriver, fake_with_pane};
use super::super::worktree_git_fixture::GitWorktreeFixture;
use super::MAX_EPHEMERAL_AGE_HOURS;
use crate::runtime::RuntimeKind;

/// A manager over a fake driver whose panes prove ownership (#8935).
async fn manager(dir: &tempfile::TempDir) -> (SessionManager, std::sync::Arc<FakeTmuxDriver>) {
    let fake = fake_with_pane();
    let mgr = SessionManager::new(dir.path(), fake.clone())
        .await
        .expect("manager");
    (mgr, fake)
}

/// A record shaped as the launch route writes it: `ws` is both the cwd and
/// the workspace, the SM does not own it, and the request sent
/// `ephemeral: false`.
async fn launch(mgr: &SessionManager, ws: &Path, runtime: RuntimeKind) -> SessionRecord {
    mgr.create_with_id(
        ManagedSessionId::new(),
        "a task".into(),
        Some(ws.to_path_buf()),
        None,
        Some(ws.to_path_buf()),
        None,
        None,
        runtime,
        false,
        false,
    )
    .await
    .expect("create")
}

/// Set `id`'s state; `aged` backdates it past the reap age.
async fn set_state(
    mgr: &SessionManager,
    id: &ManagedSessionId,
    state: ManagedSessionState,
    aged: bool,
) {
    let mut record = mgr.get(id).await.expect("record");
    record.state = state;
    if aged {
        record.created_at = Utc::now() - chrono::Duration::hours(MAX_EPHEMERAL_AGE_HOURS + 1);
    }
    mgr.store
        .write()
        .await
        .upsert(record)
        .await
        .expect("write the record");
}

/// A finished micro run: launched, then `Stopped` by the runtime reaper and
/// older than the reap age.
async fn finished_micro(mgr: &SessionManager, ws: &Path) -> SessionRecord {
    let micro = launch(mgr, ws, RuntimeKind::TcodeMicro).await;
    assert!(micro.ephemeral, "premise: a micro record is ephemeral");
    set_state(mgr, &micro.id, ManagedSessionState::Stopped, true).await;
    micro
}

async fn reap(mgr: &SessionManager) -> usize {
    mgr.reap_aged_ephemeral(chrono::Duration::hours(MAX_EPHEMERAL_AGE_HOURS))
        .await
        .expect("reap")
}

fn kills(fake: &FakeTmuxDriver) -> Vec<String> {
    fake.kill_calls.lock().expect("kill calls").clone()
}

/// #13775: an on-main micro record is torn down beside an `Active` Claude
/// Code PM on the same checkout, on a dirty checkout, and with both. Each
/// variant failed before the fix: the #3764 foreign-claim guard refused the
/// PM's checkout, and the #4118 dirt guard skipped the dirty one. The PM's
/// record, its tmux session and the checkout's files are untouched.
/// Test: itself.
#[tokio::test]
async fn an_on_main_micro_record_is_reaped_beside_an_active_pm_on_a_dirty_checkout() {
    for (with_pm, dirty) in [(true, false), (false, true), (true, true)] {
        let case = format!("pm={with_pm} dirty={dirty}");
        let fx = GitWorktreeFixture::new();
        let dir = crate::test_support::hermetic_temp_dir();
        let (mgr, fake) = manager(&dir).await;
        let pm = if with_pm {
            let pm = launch(&mgr, &fx.repo, RuntimeKind::ClaudeCode).await;
            set_state(&mgr, &pm.id, ManagedSessionState::Active, false).await;
            Some(pm)
        } else {
            None
        };
        let micro = finished_micro(&mgr, &fx.repo).await;
        if dirty {
            std::fs::write(fx.repo.join("unsaved.txt"), "work\n").expect("dirty the checkout");
        }

        assert_eq!(reap(&mgr).await, 1, "{case}");

        let after = mgr.get(&micro.id).await.expect("micro record");
        assert_eq!(after.state, ManagedSessionState::Decommissioned, "{case}");
        assert_eq!(
            kills(&fake),
            [FAKE_SESSION_ID.to_string()],
            "{case}: one kill"
        );
        assert!(
            !fake.session_exists(&micro.tmux_name),
            "{case}: micro tmux killed"
        );
        if let Some(pm) = pm {
            let pm_after = mgr.get(&pm.id).await.expect("PM record");
            assert_eq!(pm_after.state, ManagedSessionState::Active, "{case}");
            assert_eq!(
                pm_after.workspace_path.as_deref(),
                Some(fx.repo.as_path()),
                "{case}"
            );
            assert!(fake.session_exists(&pm.tmux_name), "{case}: PM tmux kept");
        }
        assert!(fx.repo.join("README.md").exists(), "{case}: checkout kept");
        assert_eq!(
            dirty,
            fx.repo.join("unsaved.txt").exists(),
            "{case}: work kept"
        );
    }
}

/// #13775 control: an aged ephemeral record of any runtime but `tcode-micro`,
/// on the main checkout, keeps both reap guards as on main. An `Active` PM on
/// the checkout refuses it (#3764), and a dirty checkout skips it (#4118):
/// not decommissioned, not killed, the work on disk. Before the fix the
/// guard skip applied to every unowned on-main record, so both were reaped.
/// Test: itself.
#[tokio::test]
async fn an_aged_non_micro_ephemeral_record_on_main_keeps_both_guards() {
    for runtime in [RuntimeKind::ClaudeCode, RuntimeKind::Tcode] {
        for (with_pm, dirty) in [(true, false), (false, true)] {
            let case = format!("{runtime:?} pm={with_pm} dirty={dirty}");
            let fx = GitWorktreeFixture::new();
            let dir = crate::test_support::hermetic_temp_dir();
            let (mgr, fake) = manager(&dir).await;
            if with_pm {
                let pm = launch(&mgr, &fx.repo, RuntimeKind::ClaudeCode).await;
                set_state(&mgr, &pm.id, ManagedSessionState::Active, false).await;
            }
            let record = mgr
                .create_with_id(
                    ManagedSessionId::new(),
                    "a task".into(),
                    Some(fx.repo.clone()),
                    None,
                    Some(fx.repo.clone()),
                    None,
                    None,
                    runtime,
                    true,
                    false,
                )
                .await
                .expect("create");
            assert!(record.ephemeral, "{case}: premise");
            set_state(&mgr, &record.id, ManagedSessionState::Stopped, true).await;
            if dirty {
                std::fs::write(fx.repo.join("unsaved.txt"), "work\n").expect("dirty the checkout");
            }

            assert_eq!(reap(&mgr).await, 0, "{case}");

            let after = mgr.get(&record.id).await.expect("record");
            assert_eq!(after.state, ManagedSessionState::Stopped, "{case}");
            assert!(kills(&fake).is_empty(), "{case}: {:?}", kills(&fake));
            assert!(fake.session_exists(&record.tmux_name), "{case}: tmux kept");
            assert_eq!(
                dirty,
                fx.repo.join("unsaved.txt").exists(),
                "{case}: work kept"
            );
        }
    }
}

/// #4118 control: a finished micro run whose session worktree holds unsaved
/// work is still skipped — not decommissioned, not killed, the work on disk.
/// Test: itself.
#[tokio::test]
async fn an_aged_micro_worktree_with_unsaved_work_is_kept() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_worktree("micro-dirty");
    std::fs::write(wt.join(WORKTREE_SENTINEL_FILE), b"").expect("write sentinel");
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = manager(&dir).await;
    let micro = finished_micro(&mgr, &wt).await;
    std::fs::write(wt.join("unsaved.rs"), "// never committed\n").expect("dirty the worktree");

    assert_eq!(reap(&mgr).await, 0);

    let after = mgr.get(&micro.id).await.expect("micro record");
    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert!(kills(&fake).is_empty(), "{:?}", kills(&fake));
    assert!(fake.session_exists(&micro.tmux_name));
    assert!(wt.join("unsaved.rs").exists(), "the work stays on disk");
}

/// #13775: a finished micro run on a clean, pushed session worktree is torn
/// down — decommissioned, killed, its worktree removed — beside an `Active`
/// PM on the main checkout. Both guards still run for it and pass, so this
/// held before the fix too; it pins that the fix keeps the worktree site.
/// Test: itself.
#[tokio::test]
async fn an_aged_clean_micro_worktree_is_torn_down() {
    let fx = GitWorktreeFixture::new();
    let wt = fx.add_worktree("micro-clean");
    std::fs::write(wt.join(WORKTREE_SENTINEL_FILE), b"").expect("write sentinel");
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = manager(&dir).await;
    let pm = launch(&mgr, &fx.repo, RuntimeKind::ClaudeCode).await;
    set_state(&mgr, &pm.id, ManagedSessionState::Active, false).await;
    let micro = finished_micro(&mgr, &wt).await;

    assert_eq!(reap(&mgr).await, 1);

    let after = mgr.get(&micro.id).await.expect("micro record");
    assert_eq!(after.state, ManagedSessionState::Decommissioned);
    assert_eq!(kills(&fake), [FAKE_SESSION_ID.to_string()]);
    assert!(!fake.session_exists(&micro.tmux_name));
    assert!(!wt.exists(), "the worktree is removed");
    assert_eq!(
        mgr.get(&pm.id).await.expect("PM record").state,
        ManagedSessionState::Active
    );
    assert!(fake.session_exists(&pm.tmux_name));
}

/// #13927: `decommission-ephemeral` (`sweep_all_ephemeral`) leaves an
/// in-flight micro run alone and still reaps finished or stale ones; a
/// non-micro ephemeral session is swept as before, live or not.
/// Each case is `(runtime, state, tmux live, swept)`. Before the fix the
/// sweep's `include_active` skipped every liveness probe, so the two live
/// in-flight micro cases were decommissioned.
/// Test: itself.
#[tokio::test]
async fn the_ephemeral_sweep_spares_an_in_flight_micro_run() {
    use ManagedSessionState::{Active, Provisioning, Stopped};
    let cases = [
        (RuntimeKind::TcodeMicro, Active, true, false),
        (RuntimeKind::TcodeMicro, Provisioning, true, false),
        (RuntimeKind::TcodeMicro, Active, false, true),
        (RuntimeKind::TcodeMicro, Stopped, true, true),
        (RuntimeKind::ClaudeCode, Active, true, true),
    ];
    for (runtime, state, live, swept) in cases {
        let case = format!("{runtime:?} {state:?} live={live}");
        let fx = GitWorktreeFixture::new();
        let dir = crate::test_support::hermetic_temp_dir();
        let (mgr, fake) = manager(&dir).await;
        let record = mgr
            .create_with_id(
                ManagedSessionId::new(),
                "a task".into(),
                Some(fx.repo.clone()),
                None,
                Some(fx.repo.clone()),
                None,
                None,
                runtime,
                true,
                false,
            )
            .await
            .expect("create");
        set_state(&mgr, &record.id, state.clone(), false).await;
        if !live {
            fake.kill_session(&record.tmux_name)
                .expect("end the tmux session");
        }

        let outcome = mgr.sweep_all_ephemeral(false).await.expect("sweep");

        assert_eq!(outcome.count(), usize::from(swept), "{case}");
        let after = mgr.get(&record.id).await.expect("record").state;
        let expected = if swept {
            ManagedSessionState::Decommissioned
        } else {
            state
        };
        assert_eq!(after, expected, "{case}");
        if live && !swept {
            assert!(fake.session_exists(&record.tmux_name), "{case}: tmux kept");
        }
    }
}

/// #13927: a liveness probe that errors for one in-flight micro run skips
/// that record (it may be live) and does not abort the sweep: another
/// ephemeral session is still reaped, and the sweep returns `Ok`. Before the
/// fix the probe's `?` aborted the whole sweep.
/// Test: itself.
#[tokio::test]
async fn a_failed_micro_probe_skips_the_record_and_the_sweep_goes_on() {
    let dir = crate::test_support::hermetic_temp_dir();
    let (mgr, fake) = manager(&dir).await;
    let mut created = Vec::new();
    let mut fixtures = Vec::new();
    for runtime in [RuntimeKind::TcodeMicro, RuntimeKind::ClaudeCode] {
        let fx = GitWorktreeFixture::new();
        let record = mgr
            .create_with_id(
                ManagedSessionId::new(),
                "a task".into(),
                Some(fx.repo.clone()),
                None,
                Some(fx.repo.clone()),
                None,
                None,
                runtime,
                true,
                false,
            )
            .await
            .expect("create");
        set_state(&mgr, &record.id, ManagedSessionState::Active, false).await;
        created.push(record);
        fixtures.push(fx);
    }
    let (micro, other) = (&created[0], &created[1]);
    fake.probe_fails_for
        .lock()
        .expect("probe failures")
        .push(micro.tmux_name.clone());

    let outcome = mgr
        .sweep_all_ephemeral(false)
        .await
        .expect("a failed micro probe must not abort the sweep");

    assert_eq!(outcome.count(), 1);
    assert_eq!(
        mgr.get(&other.id).await.expect("other record").state,
        ManagedSessionState::Decommissioned
    );
    assert_eq!(
        mgr.get(&micro.id).await.expect("micro record").state,
        ManagedSessionState::Active
    );
    assert_eq!(kills(&fake).len(), 1, "only the other session is killed");
}
