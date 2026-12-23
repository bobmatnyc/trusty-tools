//! `tm memory <action>` dispatcher.
//!
//! Why (issue #4837): a thin translation layer — clap args in, library call
//! out, report rendered. All import logic lives in
//! [`trusty_mpm::core::memory_import`] so it is testable without a CLI.
//! What: [`memory`] routes [`MemoryAction`] — `import` here,
//! `import-auto-memory` (#7685) in [`super::memory_auto_import`], and the no-MCP
//! `recall`/`remember`/`note` verbs (#8352), `forget` (#9340) and `get`
//! (#13438) in [`super::memory_verbs`] — and renders the result either as the
//! machine-readable JSON report (`--json`) or a per-file human summary.
//! Exits non-zero when any file failed, so a script can gate on it.
//! Test: `cli_parses_memory_import*` in `memory_import_cli_tests.rs`; the import behaviour is
//! covered by `core::memory_import::tests`.

use anyhow::Context as _;
use trusty_mpm::core::memory_import::{ImportOptions, ImportReport, ImportStatus};
// #8352: the no-MCP palace verbs share this dispatcher.
use trusty_mpm::core::memory_verbs::{FactSlot, MemoryVerb};

use crate::cli::MemoryAction;

/// Run a `tm memory` action.
///
/// Why: keeps `main.rs`'s dispatch table one line per command group.
/// What: builds [`ImportOptions`] from the parsed flags, runs the import, and
/// prints the report. Returns `Err` when at least one file failed so the
/// process exits non-zero.
/// Test: `cli_parses_memory_import`, `cli_parses_memory_import_dry_run_json`.
pub(crate) async fn memory(action: MemoryAction) -> anyhow::Result<()> {
    match action {
        MemoryAction::Import {
            dir,
            palace,
            dry_run,
            refresh,
            json,
            allow_secret_like,
            memory_socket,
        } => {
            let opts = ImportOptions {
                dir,
                palace,
                dry_run,
                refresh,
                allow_secret_like,
                memory_socket,
            };
            let report = trusty_mpm::core::memory_import::run_import(&opts).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).context("serialise import report")?
                );
            } else {
                print_summary(&report);
            }
            if report.failed > 0 {
                anyhow::bail!("{} file(s) failed to import", report.failed);
            }
            Ok(())
        }
        // #7685: its own file — see `memory_auto_import`.
        MemoryAction::ImportAutoMemory {
            project,
            palace,
            json,
            memory_socket,
        } => {
            super::memory_auto_import::import_auto_memory(project, palace, json, memory_socket)
                .await
        }
        // #8352: the no-MCP verbs — their own file, see `memory_verbs`.
        MemoryAction::Recall {
            query,
            palace,
            top_k,
            room,
            wing,
            min_score,
            json,
            memory_socket,
        } => {
            let verb = MemoryVerb::Recall {
                query,
                top_k,
                room,
                wing,
                min_score,
            };
            super::memory_verbs::run(verb, palace, memory_socket, json).await
        }
        MemoryAction::Remember {
            text,
            palace,
            room,
            tags,
            fact_key,
            expires_at,
            verify,
            json,
            memory_socket,
        } => {
            let verb = MemoryVerb::Remember {
                text,
                room,
                tags,
                slot: FactSlot {
                    fact_key,
                    expires_at,
                    verify,
                },
            };
            super::memory_verbs::run(verb, palace, memory_socket, json).await
        }
        MemoryAction::Note {
            content,
            palace,
            room,
            tags,
            fact_key,
            expires_at,
            verify,
            json,
            memory_socket,
        } => {
            let verb = MemoryVerb::Note {
                content,
                room,
                tags,
                slot: FactSlot {
                    fact_key,
                    expires_at,
                    verify,
                },
            };
            super::memory_verbs::run(verb, palace, memory_socket, json).await
        }
        // #9340: delete one drawer by id, or by the slot it holds, over the same socket.
        MemoryAction::Forget {
            drawer_id,
            fact_key,
            palace,
            json,
            memory_socket,
        } => match (drawer_id, fact_key) {
            (Some(drawer_id), None) => {
                let verb = MemoryVerb::Forget { drawer_id };
                super::memory_verbs::run(verb, palace, memory_socket, json).await
            }
            (None, Some(fact_key)) => {
                super::memory_verbs::run_forget_fact_key(&fact_key, palace, memory_socket, json)
                    .await
            }
            // clap enforces exactly one; this arm only guards a parser change.
            _ => anyhow::bail!("pass exactly one of <DRAWER_ID> and --fact-key"),
        },
        // #13438: read one drawer by id over the same socket.
        MemoryAction::Get {
            drawer_id,
            palace,
            json,
            memory_socket,
        } => {
            let verb = MemoryVerb::Get { drawer_id };
            super::memory_verbs::run(verb, palace, memory_socket, json).await
        }
        // #9544: move a palace to a new id over the socket.
        MemoryAction::Rename {
            old,
            new,
            replace_empty,
            json,
            memory_socket,
        } => {
            let out = trusty_mpm::core::memory_rename::rename_palace(
                &old,
                &new,
                replace_empty,
                memory_socket,
            )
            .await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&out).context("serialise rename answer")?
                );
            } else {
                println!("renamed palace {old} -> {new}; {old} now resolves to {new}");
                if let Some(trashed) = out["trashed_target"].as_str() {
                    println!("replaced empty palace moved to {trashed}");
                }
            }
            Ok(())
        }
        // #11625: the MCP-only tools, in their own file.
        MemoryAction::Tool(action) => super::memory_tool_verbs::run(action).await,
    }
}

/// Render the human-readable summary.
///
/// Why: the JSON report is for scripts; an operator running this by hand wants
/// one line per file plus a total, not 148 JSON objects.
/// What: prints `<status> <file> [drawer_id] [detail]` per file, then a count
/// line. Nothing here is parsed by anything — `--json` is the machine surface.
/// Test: exercised indirectly by the CLI parse tests; output is cosmetic.
fn print_summary(report: &ImportReport) {
    for file in &report.files {
        let status = match file.status {
            ImportStatus::Created => "created",
            ImportStatus::Skipped => "skipped",
            ImportStatus::Refreshed => "refreshed",
            ImportStatus::WouldCreate => "would-create",
            ImportStatus::WouldSkip => "would-skip",
            ImportStatus::WouldRefresh => "would-refresh",
            ImportStatus::Failed => "FAILED",
        };
        let drawer = file.drawer_id.as_deref().unwrap_or("-");
        let detail = file.detail.as_deref().unwrap_or("");
        println!("{status:<12} {:<48} {drawer} {detail}", file.file);
    }
    let mode = if report.dry_run { " (dry run)" } else { "" };
    println!(
        "\n{} file(s) in {}{mode}: {} created, {} refreshed, {} skipped, {} failed → palace {}",
        report.total,
        report.dir,
        report.created,
        report.refreshed,
        report.skipped,
        report.failed,
        report.palace,
    );
}
