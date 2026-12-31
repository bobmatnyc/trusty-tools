//! `trusty-memory-admin`: offline maintenance and recovery (mm-T0q, refs
//! #14699).
//!
//! Why: owner direction 2026-12-30 — all normal memory access goes through
//! the daemon, and the verbs that open palace stores directly (repair,
//! compaction, migration, import, backup and restore, reclaim, audits) move to
//! a separate binary that agents cannot use.
//! What: [`AdminCli`] is the binary's clap tree; [`run_admin`] runs the agent
//! check ([`super::admin_gate::admin_caller_check`]), then the operator
//! presence check ([`super::admin_presence`], #14843), and then dispatches to
//! the same library handlers the verbs used before. [`moved_to_admin`] is the
//! error `trusty-memory` answers for a verb that moved here.
//! Test: `every_admin_verb_parses`, `moved_verb_names_the_admin_binary`,
//! `kg_rebuild_dry_run_still_requires_a_maintenance_pass`.

use anyhow::Result;
use clap::{Parser, Subcommand};

use super::admin_gate::admin_caller_check;
use super::admin_presence::{authenticator, run_present};
use super::audit_secrets::AuditArgs;
use super::backfill_report::ReportOptions;
use super::kg_rebuild::KgRebuildOptions;
use super::kuzu_import::ImportSource;
use super::palace::PalaceAction;
use super::rooms::RoomsAction;

/// The admin binary's name.
pub const ADMIN_BIN: &str = "trusty-memory-admin";

/// Top-level CLI for `trusty-memory-admin`.
#[derive(Debug, Parser)]
#[command(
    name = "trusty-memory-admin",
    version,
    about = "Offline maintenance and recovery for trusty-memory palaces (operator only)",
    long_about = "Offline maintenance and recovery for trusty-memory palaces. These verbs \
                  open palace stores directly, so the binary refuses to run under an agent \
                  (a Claude Code process in its ancestry, an unreadable ancestry, or an \
                  agent-session environment marker). It then asks for Touch ID or the \
                  login password before every verb, and refuses over SSH and off macOS \
                  (exit 77). Normal memory use goes through the daemon: `trusty-memory` \
                  and the MCP tools."
)]
pub struct AdminCli {
    /// Increase tracing verbosity (`-v` = debug, `-vv` = trace).
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    /// The verb.
    #[command(subcommand)]
    pub command: AdminCommand,
}

/// The admin verbs. Each one was a `trusty-memory` verb before mm-T0q, with
/// the same arguments.
#[derive(Debug, Subcommand)]
pub enum AdminCommand {
    /// Import memories from another memory system (kuzu-memory, #277).
    Import {
        /// The source system.
        #[command(subcommand)]
        source: ImportSource,
    },

    /// Re-run auto-KG extraction across every drawer, and the KG repair passes.
    // #5401: --dry-run previews whichever maintenance pass was asked for, so it
    // requires the GROUP rather than one named flag.
    #[command(
        name = "kg-rebuild",
        group = clap::ArgGroup::new("kg_maintenance")
            .args(["purge_stale_subjects", "merge_punctuated_twins"])
            .multiple(true)
    )]
    KgRebuild(KgRebuildOptions),

    /// Inspect or apply the ADR-0027 room registry back-fill.
    #[command(subcommand_required = true)]
    Rooms {
        /// The rooms action.
        #[command(subcommand)]
        action: RoomsAction,
    },

    /// Palace store maintenance: stats, compact, legacy-kg, deletions,
    /// reclaim, backup, restore, migrate.
    #[command(subcommand_required = true)]
    Palace {
        /// The palace action.
        #[command(subcommand)]
        action: PalaceAction,
    },

    /// Read-only audits of stored drawers (#8645).
    Audit(AuditArgs),

    /// Rank drawers by how often they are injected (ADR-0028). Read-only.
    BackfillReport(ReportOptions),

    /// The doctor checks that open palace stores: palace format and embedder
    /// identity (mm-T0r). `trusty-memory doctor` runs the rest.
    Doctor,
}

/// Run one admin verb, after the agent check and the presence check.
///
/// Why: both checks run before any argument is acted on, so no verb can open
/// a store for an agent caller or without a person at the Mac.
/// What: [`admin_caller_check`] first, the deny-list filter; its refusal is
/// the error (exit 1). Then [`run_present`] with the production
/// [`authenticator`]; its refusal is a
/// [`PresenceRefused`](super::admin_presence::PresenceRefused) (exit 77).
/// Then [`dispatch`].
/// Test: `every_admin_verb_parses`; the agent check in
/// `agent_ancestor_is_refused`, `unreadable_ancestry_is_refused`; that it runs
/// before the verb in `admin_binary_refuses_an_agent_marker_before_any_verb_runs`;
/// the presence check in `admin_binary_refuses_without_presence_and_writes_nothing`.
pub async fn run_admin(command: AdminCommand) -> Result<()> {
    admin_caller_check()?;
    // See #14843: operator presence, before any store opens.
    let auth = authenticator();
    run_present(command, auth.as_ref(), dispatch).await
}

/// One arm per [`AdminCommand`], each calling the handler the verb used
/// before. Reached only through [`run_admin`]'s two checks.
async fn dispatch(command: AdminCommand) -> Result<()> {
    match command {
        AdminCommand::Import { source } => super::kuzu_import::handle_import(source).await,
        AdminCommand::KgRebuild(options) => {
            super::kg_rebuild::handle_kg_rebuild_with(options).await
        }
        AdminCommand::Rooms {
            action: RoomsAction::Backfill { palace, apply, .. },
        } => super::rooms::handle_rooms_backfill(palace, apply).await,
        AdminCommand::Palace { action } => super::palace::dispatch(action).await,
        AdminCommand::Audit(args) => super::audit_secrets::dispatch(args).await,
        AdminCommand::BackfillReport(options) => {
            super::backfill_report::handle_backfill_report(options).await
        }
        AdminCommand::Doctor => super::doctor::handle_store_doctor(),
    }
}

/// The error `trusty-memory <verb>` answers for a verb that moved to the
/// admin binary.
///
/// Why: a muscle-memory or scripted call gets the new home instead of a clap
/// usage error, and nothing opens a store.
/// Test: `moved_verb_names_the_admin_binary`.
pub fn moved_to_admin(verb: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "`trusty-memory {verb}` opens palace stores directly and moved to the operator-only \
         admin binary: run `{ADMIN_BIN} {verb}` from a plain terminal (it refuses agents). \
         Normal memory access goes through the daemon."
    )
}

#[cfg(test)]
#[path = "admin_cli_tests.rs"]
mod tests;
