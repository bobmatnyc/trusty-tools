//! The `mpm.dbatg.*` method bodies: PM ledger `init`, `batch` and `show`
//! (#9758).
//!
//! Why: DOC-82 LDG-3.3 wants one set of methods with identical schema,
//! limits and exit codes behind the daemon socket, the MCP tool and the CLI.
//! The daemon is the preferred writer; when it is down, `tm dbatg` runs the
//! same body in-process under the same store lock (owner ruling, #9758
//! amendment).
//! What: [`init`], [`batch`] and [`show`] call `trusty_architect::ledger`
//! with the system clock, this crate's credential scanner
//! ([`scan_for_credentials`]) and the host code registry at
//! [`registry_path`]. [`METHODS`] names what the daemon serves; the rest of
//! the family (`digest`, `fresh`, `stamp`, …) is #9995.
//! Test: `dbatg_methods_round_trip_over_the_daemon_socket`,
//! `dbatg_cli_falls_back_in_process_when_the_daemon_is_down`.
//!
//! # Spec References
//! - [`SPEC-LEDGER-02~draft`](docs/specs/DOC-82-portfolio-intent-ledger-dashboard.md#SPEC-LEDGER-02~draft)

use std::path::{Path, PathBuf};

use serde::Serialize;
use trusty_architect::SystemClock;
use trusty_architect::ledger::rpc::{
    BatchRequest, BatchResponse, InitRequest, InitResponse, ShowRequest, StoreRef, TextResponse,
};
use trusty_architect::ledger::store::resolve_project;
use trusty_architect::ledger::writer::{self, Writer};
use trusty_architect::ledger::{Code, LedgerError, Registration, State, StorePaths, init_store};

use crate::core::session_ref_publish::scan_for_credentials;

#[cfg(test)]
#[path = "dbatg_tests.rs"]
mod tests;

/// The `mpm.dbatg.*` methods the daemon serves (#9758).
pub const METHODS: &[&str] = &["mpm.dbatg.init", "mpm.dbatg.batch", "mpm.dbatg.show"];

/// The per-host code registry: `<data dir>/dbatg/codes.json` (LDG-2.2.2).
///
/// # Errors
/// [`LedgerError::Unavailable`] when the data directory cannot be resolved.
pub fn registry_path() -> Result<PathBuf, LedgerError> {
    let dir = trusty_common::resolve_data_dir("trusty-mpm")
        .map_err(|e| LedgerError::Unavailable(format!("data dir: {e}")))?;
    Ok(dir.join("dbatg").join("codes.json"))
}

/// This process's own PM session: `$DBATG_SESSION`, else the tmux session of
/// `$TMUX_PANE` (the prototype's `_tmux_session`); `None` when neither is set.
pub fn own_session() -> Option<String> {
    if let Some(s) = std::env::var("DBATG_SESSION")
        .ok()
        .filter(|s| !s.is_empty())
    {
        return Some(s);
    }
    let pane = std::env::var("TMUX_PANE").ok()?;
    let out = std::process::Command::new("tmux")
        .args(["display-message", "-p", "-t", &pane, "#{session_name}"])
        .output()
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !name.is_empty()).then_some(name)
}

/// The refusal of a write to a store that is not provably the caller's own.
///
/// Why: LDG-3.6 — a PM session writes only its own store. `tm dbatg` refuses
/// before anything is sent or written, so the answer is the same whether the
/// daemon is up or down (#9758); the `tm serve --stdio` bridge refuses an
/// MCP write the same way (#10153).
/// What: [`LedgerError::Invalid`] (exit 2: refused input, nothing written)
/// naming the store and the caller's own session, or that it is unknown.
/// Test: `a_pm_writing_another_sessions_store_is_refused_cli_daemon_up`.
pub fn foreign_store(project: &Path, session: &str, own: Option<&str>) -> LedgerError {
    let own = own.map_or_else(
        || "this session is unknown: set DBATG_SESSION".to_owned(),
        |s| format!("this session is {s}"),
    );
    LedgerError::Invalid(format!(
        "a PM writes only its own store (LDG-3.6): {session} in {} is not this \
         session's ({own})",
        project.display()
    ))
}

/// A registered session is live while tmux has a session of that name.
fn session_is_live(reg: &Registration) -> bool {
    std::process::Command::new("tmux")
        .args([
            "has-session",
            "-t",
            &trusty_common::tmux::exact_session_target(&reg.session),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `mpm.dbatg.init`: creates the session's store with `code`; the same code
/// and session again is a no-op.
///
/// # Errors
/// As [`init_store`]; a code a live session holds is refused.
pub fn init(req: &InitRequest) -> Result<InitResponse, LedgerError> {
    init_at(req, &registry_path()?)
}

/// [`init`] against the code registry at `registry`.
///
/// #9758: `tm dbatg`'s in-process fallback passes the registry the daemon
/// would use, never one it merely resolved for itself.
///
/// # Errors
/// As [`init`].
pub fn init_at(req: &InitRequest, registry: &Path) -> Result<InitResponse, LedgerError> {
    let launch = resolve_project(&req.project)?;
    // Refuse bad input before the host registry is touched.
    Code::parse(&req.code)?;
    StorePaths::new(&launch, &req.session)?;
    let now = writer::minute(&SystemClock);
    let paths = init_store(
        registry,
        &launch,
        &req.session,
        &req.code,
        &now,
        &session_is_live,
    )?;
    let text = std::fs::read_to_string(&paths.state).map_err(|source| LedgerError::Io {
        path: paths.state.clone(),
        source,
    })?;
    let store = StoreRef {
        project: launch,
        session: req.session.clone(),
    };
    Ok(InitResponse {
        store,
        v: State::from_json(&text)?.v,
    })
}

/// `mpm.dbatg.batch`: every op or none, under the store's lock.
///
/// # Errors
/// As [`Writer::batch`].
pub fn batch(req: &BatchRequest) -> Result<BatchResponse, LedgerError> {
    let scan = scan_for_credentials;
    Writer::new(&SystemClock, &scan).batch(req)
}

/// The MCP `show` result: the prototype's `text` and the size warnings.
///
/// Why: `show` must warn before the 16 KB refusal (#12622), and its `text`
/// is the prototype's bytes, so the warning cannot ride inside it.
/// What: `warnings` has `batch`'s shape: always present, empty under the
/// 8 KB bar. Built by the client (the MCP dispatch), never a daemon reply:
/// `mpm.dbatg.show` stays `{text}`, which a pre-#12622 client's strict
/// `TextResponse` requires.
/// Test: `dbatg_tool_show_carries_size_warnings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShowResponse {
    /// The summary line or the whole store, as the prototype prints it.
    pub text: String,
    /// `show_warning`'s line once `state.json` is past the warn bar.
    pub warnings: Vec<String>,
}

/// `mpm.dbatg.show`: the summary line or the whole store. Reads only.
///
/// # Errors
/// As [`writer::show`].
// #12622: the daemon reply stays `{text}`; a client adds the warning (`show_warnings`).
pub fn show(req: &ShowRequest) -> Result<TextResponse, LedgerError> {
    writer::show(&req.store, req.brief).map(|text| TextResponse { text })
}

/// [`show`] plus the size warning, for a client that reads the store itself.
///
/// Why: the MCP tool answers `{text, warnings}` like `batch` (#12622) while
/// the daemon reply stays `{text}`.
/// What: runs [`show`], then [`show_warnings`]; a bad store keeps its error.
/// Test: `dbatg_tool_show_carries_size_warnings`.
///
/// # Errors
/// As [`writer::show`]; the warning never turns it into an error.
pub fn show_with_warnings(req: &ShowRequest) -> Result<ShowResponse, LedgerError> {
    let text = show(req)?.text;
    Ok(ShowResponse {
        text,
        warnings: show_warnings(&req.store),
    })
}

/// The size warning for `store`, computed by the client after a good `show`.
///
/// Why: a client warns past the 8 KB bar without the daemon reply carrying it
/// (#12622). What: `show_warning`'s line, or the unreadable-size line.
/// Test: `dbatg_cli_show_warns_from_a_text_only_daemon_reply`,
/// `dbatg_show_fails_open_on_an_unreadable_size_only`.
pub fn show_warnings(store: &StoreRef) -> Vec<String> {
    size_warnings(writer::show_warning(store))
}

/// `show_warning`'s outcome as `warnings`.
///
/// #12622 fail-open check: the store was just read, so a size that cannot be
/// read (the file removed between the two reads) is reported as a warning,
/// never an error that would discard the good text.
/// Test: `dbatg_show_fails_open_on_an_unreadable_size_only`.
fn size_warnings(size: Result<Option<String>, LedgerError>) -> Vec<String> {
    match size {
        Ok(line) => line.into_iter().collect(),
        Err(e) => vec![format!("SIZE: state.json size unreadable ({e})")],
    }
}
