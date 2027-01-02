//! trusty-computer: a broker between local AI agents and a bounded cua-driver daemon.
//!
//! Why: the cua-driver daemon holds full Accessibility rights, so agents must
//! reach the desktop only through a component that narrows the tool surface,
//! hides the app menu bar, audits every call and never re-runs a retried call
//! (`docs/plans/trusty-computer-phase2.md`, issue #11460).
//! What: [`policy`] classifies the 56 cua-driver 0.23.2 tools and checks
//! arguments; [`redact`] strips AXMenuBar subtrees and fingerprints a snapshot;
//! [`audit`] is the fail-closed JSONL log; [`journal`] answers a repeated
//! `request_id`. Phase 2 adds [`driver`] (the socket client), [`manifest`]
//! (the per-lease bounded manifest), [`launcher`] and [`supervisor`] (the
//! daemon lifecycle). Phase 3 adds [`broker`] (grants, lease, operator ops),
//! `broker_call` (the call pipeline), [`broker_server`] (the sockets),
//! [`grants`], [`lease`] and [`peer`] (the uid check). Phase 4 adds
//! [`consent`] (dialog seam, codes, strikes), [`broker_operator`] (the consent
//! flow and the lockout), [`app_identity`] (the pid's real bundle) and
//! [`operator_cli`]; `broker_unlock` persists the lockout across restarts. Phase 5 adds [`mcp`], the
//! `trusty-computer-mcp` server. Phase 6 adds [`codesign`], [`launchd`] and
//! [`service_cli`] (`install-service`, `uninstall-service`). #11694 adds
//! [`screenshot`], the bounded window screenshot. #11695 adds [`menu`], the
//! menu path deny list and the menu tree `computer_read` returns. #11696 adds
//! [`mod@pointer`], click and drag at window coordinates, bounded at event time,
//! and [`window_mgmt`], focus, move and resize of the granted window only, and
//! [`clipboard`], text read (size-capped, redacted) and write, each behind its flag,
//! and [`app_quit`], a graceful quit of the granted app only (Phase D).
//! #11756 adds [`window_order`], the window-on-top gate that turns drag on.
//! #12940 adds the operator `abort` verb and #12941 the per-grant [`action_cap`].
//! #13167 adds [`verify`], the broker's gate on `verify_state` predicates.
//! #13165 adds [`paste`], a formatted paste that restores the prior clipboard.
//! #13166 adds the agent `handover` op and the operator `resume` op (`broker_handover`).
//! Test: `tests/spike_policy.rs`, `tests/spike_redact.rs`, `tests/spike_audit.rs`,
//! `tests/spike_journal.rs`, `tests/spike_supervisor.rs`, `tests/driver_client.rs`,
//! `tests/broker_spike.rs`, `tests/broker_lease.rs`, `tests/broker_fail_closed.rs`,
//! `tests/consent_fail_closed.rs`, `tests/mcp_server.rs`, `tests/install.rs`,
//! `tests/screenshot.rs`, `tests/menu_policy.rs`, `tests/pointer.rs`, `tests/window_mgmt.rs`,
//! `tests/clipboard.rs`, `tests/app_quit.rs`, `tests/window_order.rs`,
//! `tests/operator_abort.rs`, `tests/action_cap.rs`, `tests/paste.rs`, `tests/handover.rs`.

pub mod action_cap;
pub mod app_identity;
pub mod app_quit;
pub mod audit;
pub mod broker;
mod broker_agent;
mod broker_banner;
mod broker_call;
mod broker_handover;
pub mod broker_operator;
mod broker_pointer;
mod broker_request;
pub mod broker_server;
mod broker_unlock;
mod broker_window;
mod broker_zoom;
pub mod clipboard;
mod clipboard_io;
pub mod clipboard_redact;
pub mod codesign;
pub mod consent;
pub mod driver;
pub mod grants;
pub mod host;
pub mod journal;
pub mod launchd;
pub mod launcher;
pub mod lease;
pub mod manifest;
pub mod mcp;
pub mod menu;
pub mod operator_cli;
pub mod paste;
pub mod paste_confirm;
pub mod peer;
pub mod permissions;
pub mod pointer;
pub mod policy;
mod policy_rules;
// #11692: owner-only file helpers, shared with trusty-browser.
pub use trusty_daemon_common::private;
pub mod pyvalue;
pub mod redact;
pub mod screenshot;
pub mod serve;
pub mod service_cli;
pub mod supervisor;
pub mod verify;
pub mod window_mgmt;
pub mod window_order;
pub mod zoom;
