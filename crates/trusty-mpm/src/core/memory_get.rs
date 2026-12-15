//! `tm memory get <drawer-id>` — read one drawer by id over the daemon socket
//! (#13438).
//!
//! Why: a forget could not be checked by reading the drawer back; the only
//! per-id read, `memory_list`, stops at its page limit. trusty-memory serves
//! the read as the socket method `memory.drawer_get`, which is not an MCP tool.
//! What: the get-specific halves of [`super::memory_verbs::MemoryVerb::Get`] —
//! the method name, the not-found exit code, and [`drawer_found`], which reads
//! the daemon's answer. The call itself goes through
//! [`super::memory_verbs::run_verb`].
//! Test: `memory_get_tests.rs`, `tests/memory_get_socket.rs`.

use serde_json::Value;

/// The trusty-memory method `tm memory get` calls.
pub const GET_METHOD: &str = "memory.drawer_get";

/// Process exit code when the palace opened and holds no drawer with the id.
///
/// Why: a caller checking a forget must tell "gone" from "could not ask". `1`
/// is every error, `2` clap's usage error and `3` a refused slot, so the miss
/// gets its own value.
/// Test: `get_of_a_missing_drawer_exits_with_the_not_found_code`.
pub const EXIT_DRAWER_NOT_FOUND: i32 = 4;

/// Whether the daemon's `memory.drawer_get` answer reports the drawer found.
///
/// What: stub until the implementation commit.
/// Test: `drawer_found_reads_only_a_boolean_found`.
pub fn drawer_found(result: &Value) -> Result<bool, String> {
    // #13438: red-first stub; the implementation commit replaces it.
    let _ = result;
    Err("memory.drawer_get: not implemented".to_string())
}

#[cfg(test)]
#[path = "memory_get_tests.rs"]
mod tests;
