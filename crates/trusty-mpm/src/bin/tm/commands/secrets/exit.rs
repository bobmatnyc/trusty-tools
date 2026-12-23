//! The `tm secrets` exit statuses a bridge script branches on (#14103).
//!
//! Why: a mirrored `set` and `vault-apply` can end in more ways than "ok"
//! or "error", and a caller must tell them apart without parsing text.
//! Architect ruling 2026-12-23 fixes the values and their precedence.
//! What: the codes, [`VerbExit`] (an error that carries one), and
//! [`code_of`], the one mapping from a verb's result to a process status.
//! Test: `set_exit_precedence_is_4_5_3_6`,
//! `vault_apply_without_yes_exits_2_and_calls_nothing`.

use std::fmt;

/// Every store confirmed.
pub(crate) const OK: i32 = 0;
/// A client or daemon error.
pub(crate) const ERROR: i32 = 1;
/// A usage error; nothing was sent.
pub(crate) const USAGE: i32 = 2;
/// A store held a different value; nothing was written to it.
pub(crate) const CONFLICT: i32 = 3;
/// The stores disagree; the owner must reconcile them by hand.
pub(crate) const RECONCILIATION_NEEDED: i32 = 4;
/// A store failed, including a partial write, or a vault was not created.
pub(crate) const FAILED: i32 = 5;
/// The set stopped before its first write; nothing was written.
pub(crate) const STOPPED: i32 = 6;

/// A verb's non-zero exit status with its one-line stderr summary.
///
/// What: the summary names keys, stores and fixed codes only, never a
/// value or a mask.
#[derive(Debug)]
pub(crate) struct VerbExit {
    /// The process exit status.
    pub(crate) code: i32,
    /// The stderr line.
    pub(crate) message: String,
}

impl VerbExit {
    /// An exit with `code` and `message`.
    pub(crate) fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for VerbExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for VerbExit {}

/// The process status of a verb's `result`: 0, a [`VerbExit`]'s code, or 1.
///
/// Test: every `vault_cli_tests.rs` test reads its status through this.
pub(crate) fn code_of(result: &anyhow::Result<()>) -> i32 {
    match result {
        Ok(()) => OK,
        Err(e) => e.downcast_ref::<VerbExit>().map_or(ERROR, |exit| exit.code),
    }
}
