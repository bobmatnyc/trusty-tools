//! The load-bearing, idempotent `.mcp.json` patch stage of `tctl ensure`.
//!
//! Why: Claude Code reaches the trusty MCP servers (search, memory, review, mpm)
//! via the per-project `.mcp.json`. Patching it is the original, always-on core
//! of `ensure`: running twice must not duplicate entries or rewrite an unchanged
//! file — exactly the contract `trusty_common::claude_config::patch_mcp_server`
//! provides.
//!
//! What: a data table of the MCP-serving members and a one-pass upsert loop that
//! patches each member's `mcpServers.<key>` entry into `./.mcp.json`, returning a
//! per-member [`EnsureOutcome`].
//!
//! Test: `tests::mcp_members_table` pins the member table against the repo's live
//! `.mcp.json`; the file patch itself is side-effecting (covered by
//! `claude_config::patch_mcp_server`'s own tests).

use std::path::Path;

use trusty_common::claude_config::{mcp_server_entry, patch_mcp_server};

use super::report::EnsureOutcome;
use crate::commands::stable_set::{default_scope_with, is_on_host, stable_set, StableMember};

/// The project-local Claude Code MCP config file name.
///
/// Why: `ensure` patches the per-project `.mcp.json` in the current working
/// directory (Claude Code discovers it there).
/// What: the literal `.mcp.json`.
/// Test: used by [`patch_all`]; the path join is trivial.
pub const MCP_FILE: &str = ".mcp.json";

/// One MCP-serving member's `.mcp.json` entry definition.
///
/// Why: encoding the (key, command, args) triple as data keeps the upsert loop a
/// single pass and makes the table independently testable, so adding/removing a
/// member is a data edit.
/// What: `key` is the `mcpServers` object key; `command`/`args` form the stdio
/// launch entry (verified against the repo's live `.mcp.json`).
/// Test: `tests::mcp_members_table`.
struct McpMember {
    /// `mcpServers` object key.
    key: &'static str,
    /// Launch command (binary name).
    command: &'static str,
    /// Launch args (the member's stdio serve invocation).
    args: &'static [&'static str],
}

/// The MCP-serving members `ensure` wires into `.mcp.json`.
///
/// Why: the single source of truth for which members get an `.mcp.json` entry
/// and exactly how they are launched (matches the repo's live config).
/// What: search (`serve`), memory (`serve --stdio`), review (`serve --stdio`),
/// mpm (`serve --stdio`). trusty-analyze and tga are not MCP stdio servers and
/// are intentionally absent. #13770: [`members_in_scope`] drops the review row
/// on a host without its binary.
/// Test: `tests::mcp_members_table`.
fn mcp_members() -> Vec<McpMember> {
    vec![
        McpMember {
            key: "trusty-search",
            command: "trusty-search",
            args: &["serve"],
        },
        McpMember {
            key: "trusty-memory",
            command: "trusty-memory",
            args: &["serve", "--stdio"],
        },
        McpMember {
            key: "trusty-review",
            command: "trusty-review",
            args: &["serve", "--stdio"],
        },
        McpMember {
            key: "trusty-mpm",
            // One full binary (owner ruling 2026-09-27): `trusty-mpm` is only
            // a compatibility alias that execs `tm`.
            command: "tm",
            args: &["serve", "--stdio"],
        },
    ]
}

/// Patch one member's `.mcp.json` entry, returning its outcome.
///
/// Why: isolating the single-member upsert keeps [`patch_all`] a thin loop and
/// lets the idempotent primitive (`patch_mcp_server`) own the change detection.
/// What: builds the stdio entry and upserts it; maps the `bool` (changed) into a
/// human detail, and any error into a failed outcome.
/// Test: side-effecting (filesystem); `patch_mcp_server` is tested in trusty-common.
fn ensure_member(path: &Path, m: &McpMember) -> EnsureOutcome {
    let entry = mcp_server_entry(m.command, m.args);
    match patch_mcp_server(path, m.key, &entry) {
        Ok(true) => EnsureOutcome {
            member: m.key.to_owned(),
            ok: true,
            changed: true,
            detail: "added/updated".to_owned(),
        },
        Ok(false) => EnsureOutcome {
            member: m.key.to_owned(),
            ok: true,
            changed: false,
            detail: "already current".to_owned(),
        },
        Err(e) => EnsureOutcome {
            member: m.key.to_owned(),
            ok: false,
            changed: false,
            detail: e.to_string(),
        },
    }
}

/// Patch every MCP-serving member's entry into `./.mcp.json`.
///
/// Why: the always-on core of `ensure`; returns the per-member outcomes the
/// report aggregates.
/// What: upserts each member from [`mcp_members`] via [`ensure_member`] against
/// the project-local [`MCP_FILE`].
/// Test: side-effecting (filesystem); the member table is unit-tested.
pub fn patch_all() -> Vec<EnsureOutcome> {
    patch_all_in(Path::new("."))
}

/// [`patch_all`] against `<root>/.mcp.json` instead of the cwd.
///
/// Why: #10320 — the install tail's root-skip test needs a temp project dir
/// without changing the process-global cwd.
/// What: upserts each member into `root.join(MCP_FILE)`.
/// Test: `root_install_tail_writes_no_mcp_json` (verify_tail_tests).
pub fn patch_all_in(root: &Path) -> Vec<EnsureOutcome> {
    patch_all_in_with(root, is_on_host)
}

/// [`patch_all_in`] with the presence test injected (#13770).
///
/// Why: `ensure` added a `trusty-review` entry on a host without the binary,
/// so Claude Code was told to launch a server that is not there.
/// What: upserts each row of [`members_in_scope`] into `root.join(MCP_FILE)`.
/// Test: `tests::an_absent_opt_in_member_gets_no_mcp_entry_13770`.
fn patch_all_in_with(root: &Path, present: impl Fn(&StableMember) -> bool) -> Vec<EnsureOutcome> {
    let path = root.join(MCP_FILE);
    members_in_scope(present)
        .iter()
        .map(|m| ensure_member(&path, m))
        .collect()
}

/// The [`mcp_members`] rows whose stable-set member is in the bare scope.
///
/// Why (#13770): this table has no link to `StableMember`, so the opt-in skip
/// joins on the key. It reads [`default_scope_with`], the rule every bare-scope
/// site uses, not a second copy of it.
/// What: keeps a row iff its `key` is the crate name of a member
/// [`default_scope_with`] keeps. Every key names a stable-set crate.
/// Test: `tests::every_mcp_key_is_a_stable_set_crate_13770`,
/// `tests::an_absent_opt_in_member_gets_no_mcp_entry_13770`.
fn members_in_scope(present: impl Fn(&StableMember) -> bool) -> Vec<McpMember> {
    let scope = default_scope_with(stable_set(), present);
    mcp_members()
        .into_iter()
        .filter(|row| scope.iter().any(|s| s.crate_name == row.key))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: the MCP entry table is load-bearing — a wrong command/args breaks the
    /// member's MCP wiring. Pin it against the repo's live `.mcp.json`.
    /// What: asserts the four members and their exact launch entries.
    /// Test: This is the test.
    #[test]
    fn mcp_members_table() {
        let members = mcp_members();
        let keys: Vec<&str> = members.iter().map(|m| m.key).collect();
        assert_eq!(
            keys,
            vec![
                "trusty-search",
                "trusty-memory",
                "trusty-review",
                "trusty-mpm"
            ]
        );
        let search = &members[0];
        assert_eq!(search.command, "trusty-search");
        assert_eq!(search.args, &["serve"]);
        let memory = &members[1];
        assert_eq!(memory.args, &["serve", "--stdio"]);
        let mpm = &members[3];
        assert_eq!(mpm.command, "tm");
        assert_eq!(mpm.args, &["serve", "--stdio"]);
    }

    /// Why (#13770): the opt-in skip joins this table to the stable set by
    /// key. A key that names no stable-set crate would be dropped by
    /// [`members_in_scope`] on every host, and an opt-in member with no row
    /// here would make the skip a no-op.
    /// What: every row's key is a stable-set crate name, every opt-in
    /// stable-set member has a row, and with every binary present no row is
    /// dropped.
    /// Test: This is the test.
    #[test]
    fn every_mcp_key_is_a_stable_set_crate_13770() {
        let set = stable_set();
        for row in mcp_members() {
            assert!(
                set.iter().any(|s| s.crate_name == row.key),
                "{} is not a stable-set crate",
                row.key
            );
        }
        for opt_in in set.iter().filter(|s| s.is_opt_in()) {
            assert!(
                mcp_members().iter().any(|row| row.key == opt_in.crate_name),
                "{} has no MCP row",
                opt_in.crate_name
            );
        }
        assert_eq!(members_in_scope(|_| true).len(), mcp_members().len());
    }

    /// Why (#13770): `tctl ensure` wrote a `trusty-review` entry on a host
    /// without the binary.
    /// What: patches a temp project with review absent: the file holds every
    /// other key and no `trusty-review`; with review present it holds all four.
    /// Test: This is the test.
    #[test]
    fn an_absent_opt_in_member_gets_no_mcp_entry_13770() {
        let keys = |present: fn(&StableMember) -> bool| -> Vec<String> {
            let dir = tempfile::tempdir().expect("tempdir");
            let outcomes = patch_all_in_with(dir.path(), present);
            assert!(outcomes.iter().all(|o| o.ok), "{outcomes:?}");
            let text = std::fs::read_to_string(dir.path().join(MCP_FILE)).expect("read");
            let v: serde_json::Value = serde_json::from_str(&text).expect("json");
            let mut keys: Vec<String> = v["mcpServers"]
                .as_object()
                .expect("mcpServers")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(|m| !m.is_opt_in()),
            vec!["trusty-memory", "trusty-mpm", "trusty-search"]
        );
        assert_eq!(
            keys(|_| true),
            vec![
                "trusty-memory",
                "trusty-mpm",
                "trusty-review",
                "trusty-search"
            ]
        );
    }

    /// Why (#11795): a tm session declares no trusty-review server, but
    /// `ensure` added one whenever the binary was on the host, and replaced a
    /// hand-edited entry with the standard one.
    /// What: (a) with every binary present, an empty folder gets exactly the
    /// memory, mpm and search keys; (b) a file holding the three current
    /// entries plus an edited review entry is byte-for-byte unchanged.
    /// Test: This is the test.
    #[test]
    fn ensure_never_declares_trusty_review_11795() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outcomes = patch_all_in_with(dir.path(), |_| true);
        assert!(outcomes.iter().all(|o| o.ok), "{outcomes:?}");
        let text = std::fs::read_to_string(dir.path().join(MCP_FILE)).expect("read");
        let v: serde_json::Value = serde_json::from_str(&text).expect("json");
        let mut keys: Vec<&str> = v["mcpServers"]
            .as_object()
            .expect("mcpServers")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["trusty-memory", "trusty-mpm", "trusty-search"]);

        let seeded = tempfile::tempdir().expect("tempdir");
        let path = seeded.path().join(MCP_FILE);
        let edited = serde_json::json!({
            "command": "/opt/review/bin/trusty-review",
            "args": ["serve", "--stdio", "--verbose"],
            "env": { "REVIEW_MODE": "strict" }
        });
        let before = serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                "trusty-search": mcp_server_entry("trusty-search", &["serve"]),
                "trusty-memory": mcp_server_entry("trusty-memory", &["serve", "--stdio"]),
                "trusty-review": edited,
                "trusty-mpm": mcp_server_entry("tm", &["serve", "--stdio"]),
            }
        }))
        .expect("serialize");
        std::fs::write(&path, &before).expect("seed");
        let outcomes = patch_all_in_with(seeded.path(), |_| true);
        assert!(outcomes.iter().all(|o| o.ok), "{outcomes:?}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), before);
    }
}
