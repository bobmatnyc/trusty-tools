//! Sub-subcommand ("action") enums for every `tm <group> <verb>` command
//! group referenced by [`super::Command`].
//!
//! Why (issue #2603): `cli.rs` grew to 882 SLOC — every command group's
//! action enum was inlined in one file, past the 500-SLOC production cap.
//! This mirrors the #170-#172 precedent (`ctrl/mod.rs`, `runtime/`,
//! `workflow/engine/`): one focused submodule per logical concept, re-exported
//! through a thin facade so every existing `crate::cli::<Type>` reference
//! (`main.rs`, `commands::*`, `tests*.rs`) keeps compiling unchanged.
//! What: declares one submodule per command group and re-exports its public
//! action enum(s)/arg-struct(s) at `cli::actions::*` (and, via `cli/mod.rs`,
//! at `cli::*`). Purely structural — no behavior, signature, or doc-content
//! change versus the pre-split `cli.rs`.
//! Test: unchanged — every `cli_parses_*` test in `tests.rs` /
//! `tests_projects.rs` / `tests_projects_config_tests.rs` / `tests_manager.rs`
//! still exercises these types through the same `crate::cli::<Type>` paths.

mod agent;
// #12739: `tm archive run`.
mod archive;
// #9822: `tm architect` — the Rust stand-ins for the Architect's scripts.
mod architect;
// #10063: `tm architect dashboard` — the dashboard store's verbs.
mod architect_dashboard;
mod auth;
mod catalog;
// #12897: moved from `cli/mod.rs` (SLOC cap).
mod commit_trailers;
// #10119: `tm channels routes`.
mod channels;
#[cfg(test)]
#[path = "channels_tests.rs"]
mod channels_tests;
// #8378 PR-C: `tm content install|update|status` (ADR-0064).
mod content;
mod coordinator;
// #9758: `tm dbatg` — the PM ledger writer.
mod dbatg;
mod deliverables;
// #6887: `tm divert` — the bulk-read worker.
mod divert;
// #11033: `tm savings status`.
mod savings;
// #8939: `tm env set|keys` — dotenv edits that print no value.
mod env;
// #8436: `tm fleet` — the Architect's setup and status.
mod fleet;
mod generate;
mod hooks;
// #11001: `tm il config` — the IL schedule's only writer.
mod il;
mod issue;
mod mcp;
mod memory;
// #11625: split from `memory` so it stays under the SLOC cap.
mod memory_tools;
mod meta;
mod optimizer;
mod overseer;
// #11821 P6b: `tm paths show|set` — install.toml's only writer.
mod paths;
// #6653: `tm pr` — the deterministic PR-open and merge-queue gates.
mod pr;
// #8878 PR2a: `tm presence local`.
mod presence;
mod project;
mod projects;
// #10973: moved from `cli/mod.rs` (SLOC cap).
mod reinstall;
mod repair;
// `tm rules check`: the signed-approval gate.
mod rules;
// #7521: `tm secrets` — a client of the trusty-secrets socket.
// #14699: `tm scope grant|revoke|grants`.
mod scope;
mod secrets;
mod services;
mod sessctl;
mod session;
mod shell;
// #10184: `tm skills source|sync`.
mod skills;
#[cfg(test)]
#[path = "skills_tests.rs"]
mod skills_tests;
mod slack;
mod telegram;
// #12897: `tm turns`.
mod turns;
// #5843: the `tm wait` condition-poll primitive's flag set.
mod wait;
mod watch;

pub(crate) use agent::AgentAction;
pub(crate) use architect::{ArchitectAction, UpArgs};
pub(crate) use architect_dashboard::{DashboardArgs, DashboardVerb};
pub(crate) use archive::ArchiveAction;
pub(crate) use auth::AuthAction;
pub(crate) use catalog::CatalogAction;
pub(crate) use channels::{ChannelsAction, RoutesAction};
pub(crate) use commit_trailers::CommitTrailersArgs;
pub(crate) use content::ContentAction;
pub(crate) use coordinator::CoordinatorAction;
pub(crate) use dbatg::{DbatgArgs, DbatgVerb};
pub(crate) use deliverables::{
    DeliverableKindArg, DeliverableStatusArg, DeliverablesAction, EstimationTierArg,
    MilestonesAction,
};
pub(crate) use divert::DivertAction;
pub(crate) use env::EnvAction;
pub(crate) use fleet::{FleetAction, FleetProjectAction};
pub(crate) use generate::GenerateAction;
pub(crate) use hooks::HooksAction;
pub(crate) use il::{IlAction, IlConfigAction};
pub(crate) use issue::{BoardCmd, EpicCmd, IssueCmd};
pub(crate) use mcp::{McpCmd, McpTransportArg};
pub(crate) use memory::MemoryAction;
pub(crate) use memory_tools::{MemoryKgAction, MemoryTaskAction, MemoryToolAction, ToolOutput};
pub(crate) use meta::MetaAction;
pub(crate) use optimizer::{CliCompressionLevel, OptimizerAction};
pub(crate) use overseer::OverseerAction;
pub(crate) use paths::PathsAction;
pub(crate) use pr::{
    PrBatchBuildArgs, PrCleanupArgs, PrCmd, PrMergeArgs, PrOpenArgs, PrQueueCheckArgs, PrWatchArgs,
    PrWatchCmd,
};
pub(crate) use presence::{DevicesAction, PresenceAction};
pub(crate) use project::ProjectAction;
pub(crate) use projects::{
    ClearableConfigField, ConfigAction, ProjectsAction, SettableConfigField,
};
pub(crate) use reinstall::ReinstallArgs;
pub(crate) use repair::RepairAction;
pub(crate) use rules::{RulesAction, RulesCheckArgs, RulesTextArgs};
pub(crate) use savings::{SavingsAction, SavingsGroupArg, SavingsRecordKind};
pub(crate) use scope::ScopeAction;
pub(crate) use secrets::{ArgText, ImportFormat, SecretsAction};
pub(crate) use services::ServicesAction;
pub(crate) use sessctl::SessctlAction;
pub(crate) use session::SessionAction;
pub(crate) use shell::ShellArg;
pub(crate) use skills::{SkillSourceAction, SkillsAction};
pub(crate) use slack::SlackCmd;
pub(crate) use telegram::TelegramCmd;
pub(crate) use turns::TurnsArgs;
pub(crate) use wait::{WaitArgs, WaitFor};
pub(crate) use watch::{WatchArgs, WatchCmd};
