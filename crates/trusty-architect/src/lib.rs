//! Leaf library for the trusty-mpm Architect.
//!
//! Why: the Architect's poller and launcher live in Python scripts today, and
//! `tm fleet init` must call their Rust port. A crate that `tm` calls cannot
//! depend on `trusty-mpm`, so this one is a leaf: std, serde, thiserror,
//! tracing and libc only.
//! What: the [`Tmux`] trait with a real implementation ([`SystemTmux`]) and a
//! recording fake ([`FakeTmux`]), exact pane ids ([`PaneId`]), and the input-box
//! state contract ([`InputState`]) that [`send_guarded`] enforces before it
//! sends keys. Phase A2 adds the pure-logic ports of the live prototype's
//! scripts, held to byte-identical JSON: [`classify`] (`fleet-poll.py`'s inline classifier),
//! [`classify_input`] (`input-state.py`), [`quiet`] (`quiet-sessions.py`) and
//! [`self_ctx`] (`self-ctx.py`), with [`to_python_json`] writing Python's
//! `json.dumps` shape. Phase A3a adds the poller's sensors and state
//! ([`poller`]), a bounded [`SystemTmux`], and the [`SendReading`] /
//! [`Keys`] send contract. Phase A3b-1 adds the wake send path
//! ([`poller::Waker`], [`poller::dispatch_wake`]) on a [`Clock`], with
//! [`ScriptedTmux`] and [`FakeClock`] for tests. Phase A3b-2 adds the poll
//! cycle and loop ([`poller::Runner`]) on the same seams. Phase A4 adds
//! [`verbs`], the `tm architect` commands that replace the scripts (#9822).
//! #9756 P0 adds [`ledger`], the PM Intent Ledger contract (types, ids,
//! limits, store layout, `mpm.dbatg.*` request types).
//! MB1595 adds [`sched`], the Architect's one job scheduler, and its
//! `trusty-architect-sched` binary (shadow mode, parity, cutover, rollback).
//! Its builtin [`merge_check`] job (#14154) tracks merged issues without a check.
//! #10063 adds [`dashboard`], the Architect dashboard store (formats, locking,
//! versions, batches, tally).
//! #12028 P1c adds [`technical_level`], [`level_lint`] (and its
//! `trusty-architect-level-lint` binary) and [`architect_config`], ports of
//! the Architect's level and config readers.
//! #12028 P1e adds [`writers`], ports of the Architect's state writers
//! (`state-archive.py`, `brief-id.py`, `aliases.py`) and their binaries.
//! #12028 P1f adds [`il_agent`], the dispatched agents' read-only ledger
//! access, and its binary. #12087 adds [`gh_session_track`], the
//! `gh-session-track.py` port and its binary. #12030 P3a adds
//! [`statusline_tee`], the `statusline-tee.sh` port and its binary.
//! #12281 W2a adds [`mod@rc`], the Remote Control script ports and the
//! `trusty-architect-rc` binary. #12286 W2f adds [`secondary`], the
//! secondary-user guard and its `trusty-architect-secondary-guard` binary.
//! #12280 W1c adds [`chat`], the dashboard chat's storage and data model.
//! #12287 W2g adds [`lifecycle`], the project
//! archive/decommission/restore port and its `trusty-architect-project-lifecycle`
//! binary. #12289 W3a-1 adds [`session`], the effort governor, its gated
//! send, and the two turn checks, with the `trusty-architect-session` binary.
//! #12294 W3e-1 adds [`ctxwatch`], the clear-signal watcher, with the
//! `trusty-architect-il-jobs` binary.
//! Test: `manifest_has_no_trusty_mpm_dependency` (the leaf rule);
//! `send_guarded_refuses_typed_and_sends_on_empty` (the send contract);
//! `parse_pane_matches_python_goldens` (parity).
//
// See #9171

pub mod architect_config;
mod argparse;
mod argparse_sub; // See #12028 P1e
pub mod bootstrap; // See #12290
pub mod briefs; // See #12285
pub mod build; // See #12284
pub mod chat; // See #12280
pub mod classify;
mod clock;
pub mod commit_hooks; // See #12282
// #14894: the scheduler's core activity signal to the Studio's collector.
pub mod core_activity;
pub mod ctxwatch; // See #12294
pub mod dashboard;
mod decimal_table;
mod error;
// #12153: one lib-build copy, so clippy's `duplicate_mod` stays quiet.
/// The ETXTBSY-safe stub writer the lib's unit tests share with `tests/`.
#[cfg(test)]
#[path = "../tests/exec_stub/mod.rs"]
pub(crate) mod exec_stub;
mod fake;
pub mod gh_limit; // See #12294 C3
pub mod gh_session_track; // See #12087
pub mod hooks; // See #12291 W3c-1
mod input;
// #11821 P4-f2: the local install.toml reader, parity-tested against trusty-common.
pub mod install_paths;
// #11600: Intent Ledger reads and writes (datg.py and ilio.py port), see il/mod.rs.
pub mod il;
// #12028 P1f: the `il_agent.py` port.
pub mod ids36; // See #12029
pub mod il_agent;
pub mod ilarchive; // See #12294 W3e-2
pub mod ilcron; // See #12294 W3e-2
pub mod ilsync; // See #12294 W3e-3
pub mod inbox; // See #12288
pub mod instructions; // See #12283
pub mod ledger;
// #12298: the ledger_spec_check.py port (unwired; the guards it runs stay Python).
pub mod ledger_spec;
pub mod level_lint;
pub mod lifecycle; // See #12287
pub mod mcp; // See #12300
pub mod merge_check; // See #14154
pub mod metail; // See #12294 W3e-3
mod pointer;
pub mod poller;
mod process;
pub mod profiles; // See #12285
mod pyjson;
mod pyjson_file; // See #12028 P1f
mod pyjson_load;
mod pystr;
mod pystrptime; // See #12028
mod pyval; // See #12028
pub mod questions; // See #12029 P2f
pub mod quiet;
pub mod rc; // See #12281
// #12298: the relay_provenance.py port (unwired; relay.sh still runs the Python).
pub mod relay;
// #12026: record-then-replay parity tool for the script ports.
pub mod replay;
pub mod ruling_pack; // See #12028 P1i
pub mod runtime_selftest; // See #12087
mod scripted;
pub mod secondary; // See #12286
pub mod secrets_client; // See #12295 W3f-1
// MB1595: the Architect's one job scheduler and its binary.
pub mod sched;
mod secret;
pub mod self_ctx;
pub mod share; // See #12279
// #9779: `tm architect serve`, the event-driven cycle.
pub mod serve;
pub mod session; // See #12289
mod sha1;
mod sha256;
// See #12028: the spec_drift_check.py port (P1b).
pub mod spec_drift;
pub mod statusline_tee; // See #12030 P3a
pub mod tasks; // See #12028 P1d
pub mod technical_level;
mod tmux;
pub mod transcript; // See #12277
pub mod verbs;
pub mod verify_claim; // See #12028 P1g
mod word_table; // See #12279
pub mod writers; // See #12028 P1e

pub use classify::input_state_for_send;
pub use clock::{Clock, FakeClock, SystemClock};
pub use error::{
    ConfigError, CycleError, LedgerError, MessageSinkError, NotifyError, RcStateError, RunError,
    SelfCtxError, SendError, StateError, TmuxError, TriageWriteError, UsageError, WakeError,
};
pub use fake::FakeTmux;
pub use input::{
    InputState, Recheck, SendReading, UnknownInputState, box_holds_text, classify_input,
    classify_turn, send_guarded, send_line_guarded,
};
pub use pyjson::to_python_json;
pub use scripted::ScriptedTmux;
pub use tmux::{Keys, NamedKey, PaneId, Permit, SystemTmux, TMUX_TIMEOUT, Tmux};

/// This crate's release version, which its binaries print for `--version`.
///
/// Why: #12266 — `tm doctor` compares the installed `trusty-architect-sched`
/// against the trusty-architect release this `tm` was built with.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
