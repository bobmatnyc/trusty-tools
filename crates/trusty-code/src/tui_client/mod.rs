//! `CodeEngine` — the `trusty-code-tui` engine adapter for `tcode tui` (issue
//! #3415, DOC-50 §3.3/§3.4; retransported onto the daemon's Unix socket in
//! #6637).
//!
//! Why: see `crate::tui_client`'s doc comment on the `pub mod tui_client;`
//! declaration in `lib.rs` for the full rationale (ephemeral `--stdio` CLI
//! client vs. long-lived daemon client).
//! What: [`uds_rpc`] (the framed JSON-RPC client over the daemon socket),
//! [`error::EngineError`] (this module's unified error type),
//! [`engine::CodeEngine`] (the `trusty_code_tui::TuiEngine` impl itself — the
//! module most callers want), and [`turn_view_adapter::TurnViewAdapter`]
//! (envelopes to `trusty_code_tui::turn_view` inputs, #12453 I1).
//!
//! `discovery`, `rpc` and `sse` are gone (#6637). Discovery answered "which
//! `TCODE_DAEMON_URL` or discovery file names a live daemon"; the socket path
//! is derived from the data directory, so there is nothing to discover. `rpc`
//! and `sse` were the HTTP and Server-Sent-Events halves, replaced by
//! [`uds_rpc::UdsRpcClient::call`] and [`uds_rpc::UdsRpcClient::open_stream`].
//! Test: see each submodule's own docs; the full engine flow against a real
//! daemon socket lives in `tests/tui_client_engine.rs`.
//!
//! [`uds_rpc`]: crate::tui_client::uds_rpc
//! [`error::EngineError`]: crate::tui_client::error::EngineError
//! [`engine::CodeEngine`]: crate::tui_client::engine::CodeEngine
//! [`turn_view_adapter::TurnViewAdapter`]: crate::tui_client::turn_view_adapter::TurnViewAdapter
//! [`uds_rpc::UdsRpcClient::call`]: crate::tui_client::uds_rpc::UdsRpcClient::call
//! [`uds_rpc::UdsRpcClient::open_stream`]: crate::tui_client::uds_rpc::UdsRpcClient::open_stream

pub mod engine;
mod engine_state;
pub mod error;
mod prompter_claim;
mod session_events;
mod splash;
// #12453 (I1): wire envelopes -> the shared turn view-model's inputs.
pub mod turn_view_adapter;
// #12453 (I2): the per-session feed from envelopes to the TUI's turn view.
mod turn_feed;
pub mod uds_rpc;
mod workstream_subscription;

pub use engine::{CancelOutcome, CodeEngine};
pub use error::EngineError;
pub use turn_view_adapter::TurnViewAdapter;
