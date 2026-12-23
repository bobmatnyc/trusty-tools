//! The trusty-memory daemon's socket path, as this crate dials it.
//!
//! Why (#13059): the `TrustyMemoryClient` that used to live here had no
//! production caller and is removed; the ask path and the native memory tools
//! call the daemon through [`crate::memory::checked_rpc`]. They still take
//! their socket from [`default_trusty_socket`], which stays at this path.
//! What: one function, [`default_trusty_socket`].
//! Test: `tests::default_trusty_socket_is_the_derived_daemon_path`.

use std::path::PathBuf;

/// The socket the trusty-memory daemon serves on.
///
/// Why (#3336, then #6286): this was a standalone `7775` literal that had
/// silently drifted from the daemon's real bind port. ADR-0032 removed the
/// port; the path is derived by the same `trusty_common::daemon_socket_path`
/// call the daemon makes, so there is no value left that can drift.
/// What: `trusty_common::memory_rpc::resolve_memory_socket_or_unreachable`.
/// A data directory that cannot be resolved yields a path nothing serves, so
/// the first call fails rather than aborting startup.
/// Test: `default_trusty_socket_is_the_derived_daemon_path`.
pub fn default_trusty_socket() -> PathBuf {
    trusty_common::memory_rpc::resolve_memory_socket_or_unreachable()
}

#[cfg(test)]
mod tests {
    use super::default_trusty_socket;

    /// Why (#6286): the client and the daemon must derive the SAME socket
    /// path; this asserts the client's answer against
    /// `trusty_memory::socket_path`, the daemon's own call.
    ///
    /// #7994: both calls derive their answer from `$HOME`, and `mcp::config`'s
    /// tests swap `$HOME` under `test_env::HOME_LOCK`. Reading it twice without
    /// that lock lets a swap land BETWEEN the two reads.
    /// Test: This test.
    #[test]
    fn default_trusty_socket_is_the_derived_daemon_path() {
        let _home = crate::test_env::HOME_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let expected = trusty_memory::socket_path().expect("the daemon resolves its own socket");
        assert_eq!(default_trusty_socket(), expected);
    }
}
