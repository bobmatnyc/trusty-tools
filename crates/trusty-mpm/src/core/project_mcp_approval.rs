//! Report Claude Code's OWN approval state for a project's `.mcp.json` (#7892).
//!
//! Why: the owner ruling hands `<cwd>/.mcp.json` back to Claude Code's native
//! approval flow — `enableAllProjectMcpServers`, `enabledMcpjsonServers` /
//! `disabledMcpjsonServers`, or the interactive prompt. tm neither pre-approves
//! nor suppresses entries it did not write, so `tm mcp list` and `tm doctor` owe
//! an operator a READ of that state rather than a tm-specific verdict. The one
//! write is `tm mcp add --project`, which approves the entry it declares
//! (`core::project_mcp_local_approval`, #11795).
//!
//! What: #12707 moved the pure resolver to
//! `trusty_mcp::config::claude_approval`, so `tcode` gates its `.mcp.json`
//! loading on the same state without depending on this crate. This module
//! re-exports it unchanged; every existing path keeps compiling and behaving
//! as before.
//! Test: `project_mcp_approval_tests.rs`.

pub use trusty_mcp::config::claude_approval::{Approval, ProjectMcpServer, project_mcp_state};

// The tests build settings bodies as `Value` through `use super::*`.
#[cfg(test)]
use serde_json::Value;

#[cfg(test)]
#[path = "project_mcp_approval_tests.rs"]
mod tests;
