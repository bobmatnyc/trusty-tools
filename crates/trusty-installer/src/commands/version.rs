//! `trusty-installer version` — emit trusty-installer's version + the stack release + contract floor.
//!
//! Why: `version` is the capability-discovery entry point (DOC-1 D3b / DOC-5
//! §4.2), so callers read the stack release from it.
//!
//! What: Calls `output::print_version` with the crate version (from
//! `CARGO_PKG_VERSION`) and [`stable_set::STACK_VERSION`]. When `--json` is
//! set, emits the DOC-5 capability-discovery object
//! `{"tool","tool_version","stack_version","contract_floor","contract_target"}`.
//!
//! Test: `version_human_line_names_tool_and_stack_version`,
//! `version_json_is_the_capability_discovery_object` (tests/version_output.rs).

use crate::commands::stable_set;
use crate::output;

/// Handle the `trusty-installer version` subcommand.
///
/// Why: Dispatches to the renderer so `main.rs` stays as a thin shim.
///
/// What: Calls `output::print_version(json, stable_set::STACK_VERSION)`.
///
/// Test: `version_human_line_names_tool_and_stack_version`,
/// `version_json_is_the_capability_discovery_object`.
pub fn run(json: bool) {
    // #12477: the stack release, not the Phase-0 `0.0.0-scaffold` placeholder.
    output::print_version(json, stable_set::STACK_VERSION);
}
