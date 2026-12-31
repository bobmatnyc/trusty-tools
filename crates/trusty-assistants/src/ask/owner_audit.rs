//! One audit line per owner-origin propose and grant (#12453 control 5).
//!
//! Why: the console may now send an ask as the owner's, so every owner-only
//! action it starts or approves must leave a record outside the model's text.
//! What: [`proposed`] and [`granted`] each emit one `info` event on target
//! [`AUDIT_TARGET`], into the daemon's existing log (stderr, the instance
//! log file): time, instance, action kind, action id, thread and the ask's
//! origin; #12975: a grant also says how it was granted (`via`). The ask daemon never learns the console's peer login or node, so
//! the line cannot carry them; the console's own per-ask line does.
//! Test: `super::approval::tests::an_owner_propose_and_grant_each_write_one_audit_line`,
//! `crate::ask::tests::chat_owner_presence_tests::the_granted_line_names_how_it_was_granted`,
//! `crate::ask::tests::chat_yes_tests::a_chat_yes_grant_line_says_session`.

use super::about_me::origin_name;
use super::approval::ApprovalCtx;
use crate::handoff::ledger::now;

/// The `tracing` target of every audit line, so a filter can keep them.
pub const AUDIT_TARGET: &str = "ta::owner_audit";

/// Record that `ctx`'s turn proposed action `id` of `kind`; `reused` when
/// an open proposal from the same turn was returned instead of a new one.
pub(super) fn proposed(ctx: &ApprovalCtx, kind: &str, id: &str, reused: bool) {
    tracing::info!(
        target: AUDIT_TARGET,
        at = %now(),
        event = "propose",
        instance = %ctx.instance,
        kind,
        id,
        thread = ctx.turn.thread_id(),
        origin = origin_name(ctx.turn.origin()),
        reused,
        "owner action audit"
    );
}

/// Record that `ctx`'s turn granted action `id` of `kind`; `via` is
/// `touch_id` for a presence-proved grant, `typed` for a typed `cli` yes
/// (#12975), `session` for an owner chat yes with no presence step (#13321).
pub(super) fn granted(ctx: &ApprovalCtx, kind: &str, id: &str, via: &str) {
    tracing::info!(
        target: AUDIT_TARGET,
        at = %now(),
        event = "grant",
        instance = %ctx.instance,
        kind,
        id,
        thread = ctx.turn.thread_id(),
        origin = origin_name(ctx.turn.origin()),
        via,
        "owner action audit"
    );
}
