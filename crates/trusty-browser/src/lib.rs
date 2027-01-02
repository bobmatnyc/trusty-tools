//! Trusty Browser: broker, native host and MCP server for Chrome profiles.
//!
//! Why: the Python 0.7.0 package is being ported to Rust
//! (`docs/plans/trusty-browser-rust-port.md`); every byte Python defines on
//! the wire or on disk must stay identical so no profile has to re-pair.
//! What: phase 1 shipped the library layer: [`pyjson`] (Python-exact JSON),
//! [`frame`], [`refusal`], [`proof`], [`audit`], [`registry`] and [`vault`].
//! Phase 2 adds the [`broker`] (four sockets, [`peer`] and [`peer_darwin`]
//! authentication, the pairing handshake, enrollment, grant and operator
//! ops) and the [`native_host`] relay. Phase 3 adds [`leases`], the
//! request journal and every page op ([`pages`], [`pages_url`]). Phase 5 adds
//! the `trusty-browser-mcp` stdio server: [`mcp_cli`] (flags and start-up),
//! [`mcp_server`] (JSON-RPC lines), [`mcp_tools`] (tool table and results),
//! [`mcp_args`] (FastMCP/pydantic argument rules), [`mcp_session`]
//! (`agent.sock` client), [`mcp_upload`] and [`mcp_mime`] (upload root).
//! Phase 4 adds the embedded extension and its publication ([`assets`]), the
//! Chrome host registration ([`install_host`]), the launchd job ([`launchd`]),
//! the CLI ([`cli`], [`cli_operator`]) and [`keychain_migrate`]. The guided
//! install is [`setup`] over the [`setup_machine`] seam; [`link_check`] proves the link.

pub mod assets;
pub mod audit;
pub mod broker;
mod broker_agent;
mod broker_enroll;
mod broker_service;
pub mod build_id; // #14980
pub mod casefold;
// #12436: the parent Chrome's signature proof behind a probe seam.
pub mod chrome_signature;
// #11371: leased-tab emulation.
pub mod cli;
pub mod cli_operator;
pub mod codesign;
// #11213: what the console read hides in page text; its tool follows.
mod console_text;
mod console_text_secrets;
mod console_text_urls;
mod emulation;
pub mod entropy;
pub mod frame;
pub mod grant_store;
pub mod grants;
mod handoffs; // #14815
// #14102: extra request headers of one tab and origin, and their vault values.
mod headers;
mod headers_grant;
mod headers_op;
pub mod host_exe;
pub mod install_host;
pub mod keychain_migrate;
pub mod launchd;
pub mod leases;
mod legacy;
pub mod link_check; // #14847
mod marks; // #12983
pub mod mcp_args;
pub mod mcp_cli;
mod mcp_headers;
pub mod mcp_mime;
pub mod mcp_server;
pub mod mcp_session;
pub mod mcp_tools;
pub mod mcp_upload;
pub mod native_host;
pub mod pages;
mod pages_args;
pub mod pages_capture;
// #11213: the console read page_console_read.
mod pages_console;
// #14814: page_dom, the full DOM of an attached page.
mod pages_dom;
mod pages_frames;
// #13580: page_capture_network, its redaction pass and its capture file.
mod pages_netcap;
mod pages_netcap_file;
// #14102: the active request headers a capture must hide.
mod pages_netcap_masks;
mod pages_netcap_names;
mod pages_netcap_redact;
mod pages_netcap_scan;
mod pages_ops;
mod pages_orphans;
mod pages_select;
mod pages_shapes;
// #13486: the rendering timing observer `page_timing`.
mod pages_timing;
// #13300: the Architect side panel on the paired extension port.
pub mod pages_url;
pub mod pairing;
mod panel;
mod panel_open; // #14813
mod panel_owner;
mod panel_pages; // #14813
mod panel_replies;
mod panel_send;
mod panel_state;
pub mod peer;
pub mod peer_conn;
pub mod peer_darwin;
// #11692: owner-only file helpers, shared with trusty-computer.
use trusty_daemon_common::private;
pub mod proof;
pub mod pyjson;
pub mod refusal;
pub mod registry;
// #13580: the values of secret names, and the secret shapes, masked in free text.
mod secret_edits;
mod secret_names;
mod secret_text;
// #14847: the guided install.
pub mod setup;
pub mod setup_machine;
// #13767: `serve` rotates its own launchd stderr log.
pub mod stderr_rotation;
pub mod vault;
pub mod versions; // #14980
pub mod wire;

/// The Python package version this crate reproduces.
pub const PYTHON_PARITY_VERSION: &str = "0.7.0";
