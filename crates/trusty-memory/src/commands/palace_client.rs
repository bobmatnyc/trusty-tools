//! `trusty-memory palace …` on the normal binary: daemon only (mm-T0q, refs
//! #14699).
//!
//! Why: owner direction 2026-12-30 — normal memory access goes through the
//! daemon, and offline maintenance moved to `trusty-memory-admin`. Before,
//! `palace backup` and `palace migrate` opened the store when no daemon was
//! up, and the other palace verbs always did.
//! What: [`dispatch`] answers `backup` and `migrate` through the daemon only
//! (`palace_backup::backup_via_daemon_at`,
//! `palace_migrate::migrate_via_daemon_at`); a daemon that is down is
//! `client::DaemonDown`. Every other verb answers the admin pointer
//! (`admin_cli::moved_to_admin`) and opens nothing. The full set, offline
//! paths included, is `commands::palace::dispatch`, which only the admin
//! binary calls.
//! Test: `daemon_only_verbs_with_the_daemon_down_error_and_leave_the_store_alone`,
//! `moved_palace_verbs_answer_the_admin_pointer`.

use std::path::Path;

use anyhow::{Context, Result};

use super::admin_cli::moved_to_admin;
use super::palace::PalaceAction;
use super::palace_backup::backup_via_daemon_at;
use super::palace_migrate::{migrate_request, migrate_via_daemon_at};

/// Route one `trusty-memory palace` subcommand (normal binary).
///
/// What: a moved verb answers the pointer before anything is resolved; the
/// daemon verbs resolve the socket and go to [`dispatch_at`].
/// Test: `moved_palace_verbs_answer_the_admin_pointer`.
pub async fn dispatch(action: PalaceAction) -> Result<()> {
    if let Some(verb) = moved_verb(&action) {
        return Err(moved_to_admin(&format!("palace {verb}")));
    }
    let socket =
        crate::transport::uds::socket_path().context("resolve the trusty-memory socket path")?;
    dispatch_at(&socket, action).await
}

/// [`dispatch`] against an explicit daemon socket.
///
/// Test: `daemon_only_verbs_with_the_daemon_down_error_and_leave_the_store_alone`.
pub async fn dispatch_at(socket: &Path, action: PalaceAction) -> Result<()> {
    match action {
        PalaceAction::Backup { name, dest } => {
            print!(
                "{}",
                backup_via_daemon_at(socket, &name, dest.as_deref()).await?
            );
            Ok(())
        }
        PalaceAction::Migrate {
            name,
            all,
            dry_run,
            verify,
            yes,
        } => migrate_via_daemon_at(socket, migrate_request(name, all, dry_run, verify, yes)).await,
        other => Err(moved_to_admin(&format!(
            "palace {}",
            moved_verb(&other).unwrap_or("?")
        ))),
    }
}

/// The subcommand name of a verb that moved to the admin binary, or `None`
/// for one the daemon serves.
fn moved_verb(action: &PalaceAction) -> Option<&'static str> {
    match action {
        PalaceAction::Stats { .. } => Some("stats"),
        PalaceAction::Compact { .. } => Some("compact"),
        PalaceAction::LegacyKg { .. } => Some("legacy-kg"),
        PalaceAction::Deletions { .. } => Some("deletions"),
        PalaceAction::Reclaim { .. } => Some("reclaim"),
        PalaceAction::Restore { .. } => Some("restore"),
        PalaceAction::Backup { .. } | PalaceAction::Migrate { .. } => None,
    }
}

#[cfg(test)]
#[path = "palace_client_tests.rs"]
mod tests;
