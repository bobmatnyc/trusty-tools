//! The user-scope `.claude.json` reads and the #11795 cleanup of
//! [`super::ensure`].
//!
//! Why: split from `auto_setup.rs` to keep it under the SLOC cap.
//! What: read-only entry reads and the removal of the trusty-computer entry
//! an older tm wrote.
//! Test: `auto_setup_tests.rs`.

use std::path::Path;

use serde_json::{Map, Value};
use trusty_mpm::core::mcp_config;

use super::{Env, Register, Server, entry};

/// Remove the user-scope entry an older tm wrote for a server tm never registers.
///
/// Why: #11795 — tm no longer registers trusty-computer at user scope, and
/// configs written before still hold tm's entry.
/// What: an entry equal to [`entry`] (this host's `cargo_bin` path, no args,
/// no env) is removed; any other entry is the operator's and is
/// `KeptExisting`; no entry is `NotAdded`. Nothing is ever written under the
/// server's name. Neither read quarantines: the check is
/// [`read_entry_readonly`], and the removal re-compares on its own locked read
/// ([`remove_entry`]), so a malformed config is `Failed` and untouched.
/// Test: `a_tm_written_user_scope_entry_is_removed_and_others_kept_11795`,
/// `an_unwritable_config_is_failed_not_removed`,
/// `a_malformed_config_is_left_untouched_and_failed_11795`,
/// `a_malformed_write_before_removal_is_failed_not_quarantined_11795`,
/// `an_entry_gone_or_changed_before_removal_is_not_added_11795`.
pub(super) fn drop_tm_entry(env: &Env, s: &Server) -> Register {
    // #11795: never `get_server`, which quarantines a malformed `.claude.json`.
    match read_entry_readonly(&env.config_dir, s.bin) {
        Err(e) => Register::Failed(e),
        Ok(None) => Register::NotAdded,
        Ok(Some(have)) if have != entry(env, s) => Register::KeptExisting(have.to_string()),
        Ok(Some(_)) => {
            before_remove(&env.config_dir);
            remove_entry(env, s)
        }
    }
}

#[cfg(test)]
thread_local! {
    /// #11795: test seam, run once between the entry check and its removal.
    pub(super) static BEFORE_REMOVE: std::cell::Cell<Option<fn(&Path)>> =
        const { std::cell::Cell::new(None) };
}

/// #11795: runs and clears [`BEFORE_REMOVE`].
#[cfg(test)]
fn before_remove(config_dir: &Path) {
    if let Some(hook) = BEFORE_REMOVE.take() {
        hook(config_dir);
    }
}

/// No seam outside tests.
#[cfg(not(test))]
fn before_remove(_config_dir: &Path) {}

/// `mcp_config::remove_server_if_equal` against [`entry`], as a [`Register`] outcome.
fn remove_entry(env: &Env, s: &Server) -> Register {
    // #11795: one locked, non-quarantining read compares and removes; `Ok(false)`
    // means the entry went or changed after the check, so nothing was removed.
    match mcp_config::remove_server_if_equal(&env.config_dir, s.bin, &entry(env, s)) {
        Ok(true) => Register::Removed,
        Ok(false) => Register::NotAdded,
        Err(e) => Register::Failed(format!("{e:#}")),
    }
}

/// Read one `mcpServers` entry without ever writing or renaming the config.
///
/// Why: the doctor and the opt-in check (#14847) must be read-only;
/// `mcp_config::get_server` quarantines a malformed `.claude.json`.
/// What: a missing file is `Ok(None)`; a read error, a parse failure or a
/// non-object root is `Err`.
/// Test: `doctor_rows_leave_a_malformed_config_untouched`.
pub(super) fn read_entry_readonly(config_dir: &Path, name: &str) -> Result<Option<Value>, String> {
    let root = read_root_readonly(config_dir)?;
    Ok(root.get("mcpServers").and_then(|m| m.get(name)).cloned())
}

/// [`read_entry_readonly`], but an `mcpServers` that is no object is `Err`.
///
/// Why (#14847): read as "no entry" it would be overwritten on the opt-in, and
/// the doctor would call it "not connected" (#14991). Only trusty-browser uses it.
/// Test: `a_malformed_config_is_failed_with_or_without_the_binary_14847`,
/// `doctor_names_a_broken_config_to_repair_14991`.
pub(super) fn read_entry_strict(config_dir: &Path, name: &str) -> Result<Option<Value>, String> {
    let root = read_root_readonly(config_dir)?;
    match root.get("mcpServers") {
        None => Ok(None),
        Some(Value::Object(servers)) => Ok(servers.get(name).cloned()),
        Some(_) => Err(format!(
            "`mcpServers` in {} is not a JSON object",
            config_dir.join(".claude.json").display()
        )),
    }
}

/// The config's root object, `{}` for a missing file; never writes.
fn read_root_readonly(config_dir: &Path) -> Result<Value, String> {
    let path = config_dir.join(".claude.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(Map::new()));
        }
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let root: Value = serde_json::from_str(&text)
        .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
    if !root.is_object() {
        return Err(format!("{} is not a JSON object", path.display()));
    }
    Ok(root)
}
