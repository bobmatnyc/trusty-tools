//! Per-command handlers for `trusty-installer`.
//!
//! Why: Keeping each command in its own submodule prevents `mod.rs` from
//! becoming a monolith (500-line cap; CLAUDE.md) and lets each handler be
//! tested independently.
//!
//! What: Re-exports the public `run_*` functions so `main.rs` can dispatch
//! through a single `crate::commands::*` import. Phase-0 stubs return
//! `NotYetImplemented`; fully-implemented commands (currently only `version`)
//! perform real work.
//!
//! Test: Each module has its own test section; `cargo test -p trusty-installer`
//! runs them all.

// #12488: `tm install` deploys agents and skills once content is fetched.
pub mod agent_skill_step;
pub mod auto_update;
// #13675: restart the com.trusty.browser broker on a new trusty-browser.
pub mod browser_service;
// #14979: the hand-over to `trusty-browser setup`.
pub mod browser_setup;
// #4714: `tctl install` bundle keywords (`core`, `agents`).
pub mod bundles;
pub mod config;
// #9396: `tm content update` once trusty-mpm lands.
pub mod content_step;
// #12487: hold each socket daemon's data dir at 0700 during install.
pub mod data_dirs;
pub mod dependency_graph;
// #10607: what install placed, and whether the machine still matches it.
mod deployment_probe;
pub mod deployment_record;
pub mod doctor;
pub mod ensure;
// #12739: the daily `tm archive run` LaunchAgent.
pub mod archive_plist;
// #10042: the launchd plist tctl writes for the trusty-events bus daemon.
pub mod events_plist;
// #12443: `tm install` and `tm fleet init --no-launch` once trusty-mpm lands.
pub mod fleet_init_step;
pub mod git_prereq; // #14000
pub mod install;
pub mod install_gate;
pub mod lifecycle;
pub mod macos_signing;
// #12875: checks this host cannot run, and why they do not count.
pub(crate) mod not_applicable;
pub mod passthrough;
pub mod picker;
pub mod plist_bootstrap;
pub mod plist_label;
pub mod port;
// #4470: refuse a `launchctl bootstrap` when a foreign process holds the port.
pub mod port_guard;
// #4470: fail-loud inventory — a NEW `launchctl bootstrap` site must fail a
// test rather than silently bypass the guard above (the #4475 pattern).
#[cfg(test)]
#[path = "bootstrap_sites_tests.rs"]
mod bootstrap_sites_tests;
// #12486: an on-demand start that fails carries the child's stderr tail.
pub(crate) mod on_demand_start;
pub mod prereq_refusal; // #14038
pub mod prereqs;
pub mod probe;
// #4246: the HTTP `/health` transport behind every health verdict.
pub mod probe_http;
pub mod progress_ui;
pub mod runtime;
// #12484: per-member probe table for `doctor --self-check`.
pub mod self_check_probe;
pub mod self_update;
pub mod service_bootstrap;
pub mod shadow_check;
pub mod sign;
pub mod stable_set;
pub mod stack;
// #9974: cargo-install fallback takes the launcher over from a standalone install.
pub(crate) mod standalone_launcher;
pub mod status;
// #9613: an address whose connect fails in the kernel, on every host.
#[cfg(test)]
mod dead_addr;
// #4246: stub servers + stubbed data dir shared by the probe/verify tests.
pub mod python_prereq; // #13349
#[cfg(test)]
pub mod test_support;
pub mod tmux_gap;
pub mod ui;
// #13842: `tctl uninstall trusty-review`.
pub mod uninstall;
pub mod up;
pub mod update_engine;
pub mod updates;
pub mod upgrade;
pub mod verify_launchd_state;
pub mod verify_tail;
pub mod version;

use crate::cli::AnalyzeCoreArg;
use up::config::AnalyzeMode;
use up::UpArgs;

/// Bridge clap's `tctl up` flags into `up::UpArgs` and run the orchestrator.
///
/// Why: Keeps `main.rs` a pure dispatcher and isolates the one place clap's
/// `AnalyzeCoreArg` value enum is translated into the orchestrator's
/// `AnalyzeMode`, so neither layer depends on the other's enum.
///
/// What: Maps the parsed flags into `UpArgs` (folding the global `--json` /
/// `--yes`), calls `up::run`, and returns its process exit code (DOC-12 §5).
///
/// Test: `up::tests` covers the orchestrator; this thin bridge is exercised via
/// the CLI parse tests in `cli_tests.rs`.
pub fn run_up(
    with_mpm: bool,
    no_mpm: bool,
    analyze_core: Option<AnalyzeCoreArg>,
    wait: bool,
    skip_claude_upgrade: bool,
    yes: bool,
    json: bool,
) -> i32 {
    let analyze_core = analyze_core.map(|a| match a {
        AnalyzeCoreArg::Blocking => AnalyzeMode::Blocking,
        AnalyzeCoreArg::Background => AnalyzeMode::Background,
        AnalyzeCoreArg::Skip => AnalyzeMode::Skip,
    });
    up::run(UpArgs {
        with_mpm,
        no_mpm,
        analyze_core,
        wait,
        skip_claude_upgrade,
        yes,
        json,
    })
}
