//! Which directories a live session or a live tmux pane stands in (#12224).
//!
//! Why: on 2026-11-29 a merged-branch cleanup removed `.worktrees/ta`, the
//! project root of the live session tm-ta. The cleanup checked the pull
//! request, the tip and `git status`, and nothing asked whether anything was
//! still using the directory. The `tm hook --pm-guard` rule that refuses such
//! a removal, and the merged-PR reclaim's last-moment gate, both need the same
//! answer, so it is computed once here.
//! What: [`live_roots`] is a census of every directory a live managed session
//! uses as its root ([`session_roots`]) and every live tmux pane's current
//! directory ([`pane_roots`]). [`removal_refusal`] turns a census into a
//! refusal for one deletion target: it refuses when any root is the target or
//! lies under it, and names each holder.
//!
//! # Fail direction
//!
//! Toward refusing. A store that exists but does not parse, a tmux server that
//! does not answer, a listing line that does not parse, and a pane whose path
//! tmux reports empty are all `Err`, and [`removal_refusal`] refuses on `Err`.
//! Two answers are definitive, not unknown: no store file means no sessions,
//! and a socket nothing listens on means no server. A record counts as live
//! unless its state is terminal (`decommissioned`, `deleted`); a tombstone's
//! root no longer refuses. A process under a scratch `$HOME`, which the #5784
//! host-state gate bars from the operator's tmux, sees no host panes.
//!
//! Test: `live_roots_tests.rs`, and `live_root_removal_tests.rs` in the `tm`
//! binary for the guard that reads it.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::core::bounded_proc::{BoundedError, run_bounded};
use crate::core::tmux_access::{TmuxAccess, tmux_access};
use crate::core::tmux_server::{
    PROBE_BUDGET, ambient_socket_dir, live_workspace_servers, socket_answers, socket_dir,
};

/// Who stands in a live root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveHolder {
    /// A managed session whose record is not terminal.
    Session {
        /// The session id.
        id: String,
        /// The session's tmux name.
        tmux: String,
    },
    /// A tmux pane.
    Pane {
        /// The tmux server's socket name (`default` for the default server).
        server: String,
        /// The pane's session name.
        session: String,
        /// The pane id, e.g. `%3`.
        pane: String,
    },
}

impl fmt::Display for LiveHolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session { id, tmux } => write!(f, "tm session `{tmux}` ({id})"),
            Self::Pane {
                server,
                session,
                pane,
            } => write!(
                f,
                "tmux pane {pane} of session `{session}` (server `{server}`)"
            ),
        }
    }
}

/// One directory a live holder stands in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRoot {
    /// Who stands in it.
    pub holder: LiveHolder,
    /// The directory.
    pub path: PathBuf,
}

/// The census both probes take, or why it could not be taken.
pub type Census = Result<Vec<LiveRoot>, String>;

/// Every root in `roots` that is `target` or lies under it.
///
/// Why: deleting a directory deletes everything beneath it, so a root inside
/// the target is lost too. A target inside a root is not: removing a build
/// directory from a session's checkout is ordinary cleanup.
/// What: compares raw and canonical spellings of both sides, so a symlinked or
/// `/private`-prefixed spelling still matches; a failed canonicalization keeps
/// the raw comparison, which can only add matches.
/// Test: `a_live_sessions_project_root_refuses_its_removal_12224`,
/// `a_terminal_record_or_a_sibling_tree_does_not_refuse_12224`.
pub fn roots_within<'a>(target: &Path, roots: &'a [LiveRoot]) -> Vec<&'a LiveRoot> {
    let targets = spellings(target);
    roots
        .iter()
        .filter(|root| {
            let paths = spellings(&root.path);
            targets
                .iter()
                .any(|t| paths.iter().any(|p| p.starts_with(t)))
        })
        .collect()
}

/// `path` as written, plus its canonical form when that differs.
fn spellings(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    if let Ok(canonical) = std::fs::canonicalize(path)
        && canonical != path
    {
        out.push(canonical);
    }
    out
}

/// The refusal for deleting `target`, or `None` when nothing live stands in it.
///
/// Why: the guard and the reclaim gate must say the same thing, and both must
/// treat an untaken census as a refusal, never as "nobody".
/// What: `Some` naming every holder found at or under `target`; `Some` quoting
/// the census error when it is `Err`; `None` otherwise.
/// Test: `an_unreadable_store_fails_closed_and_a_missing_one_is_empty_12224`,
/// `a_live_tmux_panes_cwd_refuses_its_removal_12224`.
pub fn removal_refusal(target: &Path, census: &Census) -> Option<String> {
    let roots = match census {
        Ok(roots) => roots,
        Err(e) => {
            return Some(format!(
                "could not establish whether a live session or tmux pane uses {} — {e} \
                 (#12224). An unanswered question is never read as \"nobody\".",
                target.display()
            ));
        }
    };
    let held = roots_within(target, roots);
    if held.is_empty() {
        return None;
    }
    let names: Vec<String> = held
        .iter()
        .map(|r| format!("{} in {}", r.holder, r.path.display()))
        .collect();
    Some(format!(
        "{} is in use by {} (#12224): {}.",
        target.display(),
        if held.len() == 1 {
            "a live holder".to_string()
        } else {
            format!("{} live holders", held.len())
        },
        names.join("; ")
    ))
}

/// The roots of every non-terminal record in `framework_root`'s session store.
///
/// Why: a session's record names its project root (`workspace_path`) and its
/// launch directory (`cwd`); tm-ta's record named `.worktrees/ta` in both.
/// What: reads `<framework_root>/session-manager/sessions.json` through the
/// same validator the daemon loads it with. No file is `Ok(empty)`; an
/// unreadable or invalid file is `Err`.
/// Test: `a_live_sessions_project_root_refuses_its_removal_12224`,
/// `an_unreadable_store_fails_closed_and_a_missing_one_is_empty_12224`.
pub fn session_roots(framework_root: &Path) -> Census {
    let store = framework_root.join("session-manager").join("sessions.json");
    let raw = match std::fs::read_to_string(&store) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "the session store {} is unreadable: {e}",
                store.display()
            ));
        }
        Ok(raw) => raw,
    };
    let data = super::store_integrity::validate(&store, &raw).map_err(|e| e.diagnostic())?;
    let mut roots = Vec::new();
    for record in data.sessions.values() {
        if record.state.is_terminal() {
            continue;
        }
        let holder = LiveHolder::Session {
            id: record.id.to_string(),
            tmux: record.tmux_name.clone(),
        };
        let mut paths: Vec<&Path> = record.workspace_path.as_deref().into_iter().collect();
        if !paths.contains(&record.cwd.as_path()) {
            paths.push(&record.cwd);
        }
        for path in paths.into_iter().filter(|p| !p.as_os_str().is_empty()) {
            roots.push(LiveRoot {
                holder: holder.clone(),
                path: path.to_path_buf(),
            });
        }
    }
    Ok(roots)
}

/// The `list-panes` format: session, pane id and current path, tab-separated.
const PANE_FORMAT: &str = "#{session_name}\t#{pane_id}\t#{pane_current_path}";

/// Parse one server's `list-panes -a -F PANE_FORMAT` output.
///
/// What: one [`LiveRoot`] per line. A line without three fields, or with an
/// empty path, is `Err`: that pane stands somewhere this probe cannot name.
/// Test: `a_pane_listing_parses_and_an_unreadable_line_fails_closed_12224`.
pub fn parse_pane_listing(server: &str, stdout: &str) -> Census {
    let mut roots = Vec::new();
    for line in stdout.lines().filter(|l| !l.trim().is_empty()) {
        let mut fields = line.splitn(3, '\t');
        let (Some(session), Some(pane), Some(path)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(format!(
                "tmux server `{server}` listed an unreadable pane line: {line:?}"
            ));
        };
        if path.trim().is_empty() {
            return Err(format!(
                "tmux server `{server}` reports no current path for pane {pane} of `{session}`"
            ));
        }
        roots.push(LiveRoot {
            holder: LiveHolder::Pane {
                server: server.to_owned(),
                session: session.to_owned(),
                pane: pane.to_owned(),
            },
            path: PathBuf::from(path),
        });
    }
    Ok(roots)
}

/// Every pane's current path on each named server in `socket_dir`.
///
/// Why: servers are addressed by socket path (`-S`), so a test can point this
/// at a private server and production at the real socket directory.
/// What: a socket nothing listens on is skipped; a socket that does not answer
/// within [`PROBE_BUDGET`], a listing that fails or times out, and an
/// unparseable listing are `Err`.
/// Test: `a_live_tmux_panes_cwd_refuses_its_removal_12224`,
/// `reclaim_spares_a_merged_clean_worktree_a_live_tmux_pane_stands_in_12224`.
pub fn pane_roots_of(socket_dir: &Path, servers: &[String]) -> Census {
    let mut roots = Vec::new();
    for server in servers {
        let socket = socket_dir.join(server);
        match socket_answers(&socket, PROBE_BUDGET) {
            Some(false) => continue,
            None => {
                return Err(format!(
                    "tmux server `{server}` ({}) did not answer within {PROBE_BUDGET:?}",
                    socket.display()
                ));
            }
            Some(true) => {}
        }
        let mut cmd = Command::new(crate::core::tmux::resolve_tmux_binary_or_bare());
        cmd.arg("-S")
            .arg(&socket)
            .args(["list-panes", "-a", "-F", PANE_FORMAT]);
        let out = run_bounded(cmd, PROBE_BUDGET).map_err(|e| match e {
            BoundedError::TimedOut => {
                format!("tmux server `{server}` did not list its panes within {PROBE_BUDGET:?}")
            }
            other => format!("tmux server `{server}` could not be listed: {other:?}"),
        })?;
        if !out.status.success() {
            return Err(format!(
                "tmux server `{server}` refused to list its panes ({}): {}",
                out.status,
                out.stderr.trim()
            ));
        }
        roots.extend(parse_pane_listing(server, &out.stdout)?);
    }
    Ok(roots)
}

/// Every live pane this process may observe: the default server and each live
/// `tm-ws-*` workspace server (#10101).
///
/// What: the socket directory comes from [`tmux_access`]. A scratch-`$HOME`
/// process the #5784 gate bars from host tmux sees no panes; a sandbox with no
/// socket directory of its own, and an unreadable socket directory, are `Err`.
/// Test: through [`pane_roots_of`]; end to end by
/// `pm_guard_refuses_removing_a_live_sessions_root_12224`.
pub fn pane_roots() -> Census {
    let dir = match tmux_access() {
        TmuxAccess::SandboxServer { tmux_tmpdir } => {
            socket_dir(Some(&tmux_tmpdir), nix::unistd::getuid().as_raw())
        }
        TmuxAccess::SandboxRefused { detail } => return Err(detail),
        TmuxAccess::Host(host) if host.is_allowed() => ambient_socket_dir(),
        TmuxAccess::Host(_) => return Ok(Vec::new()),
    };
    let mut servers = vec!["default".to_owned()];
    servers.extend(live_workspace_servers(&dir).map_err(|e| {
        format!(
            "the tmux socket directory {} is unreadable: {e}",
            dir.display()
        )
    })?);
    pane_roots_of(&dir, &servers)
}

/// Sessions and panes together; `Err` when either census could not be taken.
///
/// What: `framework_root` `None` (the install paths did not resolve) is `Err`.
/// Test: `pm_guard_refuses_removing_a_live_sessions_root_12224`.
pub fn live_roots(framework_root: Option<&Path>) -> Census {
    let root = framework_root.ok_or("the framework root did not resolve")?;
    let mut roots = session_roots(root)?;
    roots.extend(pane_roots()?);
    Ok(roots)
}

/// The merged-PR reclaim's cwd gate: a live pane first, then any process.
///
/// Why: a pane refusal names the pane, which the `lsof` refusal cannot.
/// What: [`removal_refusal`] over [`pane_roots`], then
/// [`super::worktree_liveness::process_holding`].
/// Test: `reclaim_spares_a_merged_clean_worktree_a_live_tmux_pane_stands_in_12224`.
pub(crate) fn pane_or_process_holding(path: &Path) -> Option<String> {
    removal_refusal(path, &pane_roots()).or_else(|| super::worktree_liveness::process_holding(path))
}
