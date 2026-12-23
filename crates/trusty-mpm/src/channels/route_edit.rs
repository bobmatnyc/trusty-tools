//! `tm channels routes list|add|remove`: read and propose route changes (#10119).
//!
//! Why: the channel routing table is deny by default, and a change to it
//! needs the owner's approval through a PR (#8454). Routes live in each
//! project's committed `.trusty-channels/routes.toml`, listed by the host
//! ceiling in `config.yaml`; the loader takes a file only when its bytes
//! match the default branch. The CLI must never be a way around that.
//! What: [`list`] loads the effective policy the way the daemon does and
//! [`render`] prints it. [`add`] and [`remove`] edit the project's route
//! file only on a branch other than the default one, so the change takes
//! effect only once a PR merges it. Each change is validated, then logged
//! to `channels/audit.jsonl` with who and when, then written. A change that
//! cannot be logged is not written.
//! Test: `route_edit_tests.rs`.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};
use trusty_channels::audit::{AuditEvent, AuditRecord, StateError, clip};
use trusty_channels::policy::{
    Channel, ChannelPolicy, FileState, GateError, LoadReport, MessageKind, PolicySpec,
    check_default_branch, load_effective, parse_project_file,
};

use crate::channels::audit_log::{append, audit_path};
use crate::channels::snapshot::daemon_request;

/// The route file inside a project, from its top level.
const ROUTES_DIR: &str = ".trusty-channels";
const ROUTES_FILE: &str = "routes.toml";

/// Why a route change was refused. Nothing was written or logged.
///
/// Why: every refusal names its rule, so the operator knows what to fix.
/// What: one variant per rule; no variant carries file content.
/// Test: `routes_add_on_default_branch_is_refused_without_approval_10119`,
/// `routes_add_unlogged_change_is_not_written_10119`,
/// `routes_add_invalid_route_is_refused_unwritten_10119`,
/// `routes_remove_unknown_name_is_refused_10119`.
#[derive(Debug, thiserror::Error)]
pub enum RouteEditError {
    /// No home directory, so the change cannot be logged.
    #[error("no home directory is known; a route change cannot be logged")]
    NoHome,
    /// `HEAD` is on the default branch, where an edit would skip review.
    #[error(
        "HEAD is on the default branch {default}: a route change needs the owner's approval \
         through a PR; create a branch, run this again, then open a PR"
    )]
    OnDefaultBranch {
        /// The default branch.
        default: String,
    },
    /// The project is not a repo a route PR can come from.
    #[error("the project cannot take a route PR: {0}")]
    Gate(GateError),
    /// `.trusty-channels` or `routes.toml` is a symlink or the wrong kind.
    #[error("{what} is a symlink or not a regular {kind}")]
    NotRegular {
        /// `.trusty-channels` or `routes.toml`.
        what: &'static str,
        /// `directory` or `file`.
        kind: &'static str,
    },
    /// Reading or writing the route file failed.
    #[error("{}: {reason}", path.display())]
    Io {
        /// The path.
        path: PathBuf,
        /// The I/O error.
        reason: String,
    },
    /// The change would leave a file the loader refuses.
    #[error("the change would leave an invalid routes file: {0}")]
    Invalid(String),
    /// No route of that name on that channel.
    #[error("no {channel} route named {name:?}")]
    NotFound {
        /// The channel.
        channel: Channel,
        /// The route name asked for.
        name: String,
    },
    /// The change could not be logged, so it was not written.
    #[error("the change was not written because it could not be logged: {0}")]
    Audit(StateError),
}

/// One route to add.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteAdd {
    /// The project directory (its repo's top level).
    pub project: PathBuf,
    /// The channel the route sends on.
    pub channel: Channel,
    /// The route name.
    pub name: String,
    /// The one recipient the route names.
    pub recipient: String,
    /// The kinds the route allows.
    pub kinds: Vec<MessageKind>,
}

/// A change written to the working tree, pending its PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteChange {
    /// The route file written.
    pub file: PathBuf,
    /// The branch the change sits on.
    pub branch: String,
    /// The branch a PR must merge it into.
    pub default_branch: String,
    /// Routes in the file after the change.
    pub routes: usize,
}

/// Load the routing table in effect, for every channel.
///
/// Why: `list` must show what the daemon enforces, not what a file says.
/// What: the daemon's load request under `home`, widened to every channel.
/// Test: `routes_list_prints_the_routing_table_10119`.
pub fn list(home: Option<PathBuf>) -> LoadReport {
    let mut req = daemon_request(home);
    req.channels = Channel::ALL.to_vec();
    load_effective(&req)
}

/// The routing table as text: routes in effect, each project file, findings.
///
/// Test: `routes_list_prints_the_routing_table_10119`.
pub fn render(report: &LoadReport) -> String {
    let mut out = String::new();
    if report.denied {
        out.push_str("every route is denied\n");
    }
    let routes = report.policy.routes();
    out.push_str(&format!("routes in effect: {}\n", routes.len()));
    for r in routes {
        let kinds: Vec<&str> = r.kinds().iter().map(|k| k.as_str()).collect();
        let limit = r.rate_limit();
        out.push_str(&format!(
            "  {:<9} {:<20} {:<32} {:<24} {}/{}s\n",
            r.channel().as_str(),
            r.name(),
            r.recipient(),
            kinds.join(","),
            limit.limit(),
            limit.window_secs()
        ));
    }
    if !report.per_file.is_empty() {
        out.push_str("route files:\n");
    }
    for f in &report.per_file {
        let state = match f.state {
            FileState::Effective { routes } => format!("effective ({routes} routes)"),
            FileState::Refused => "refused".into(),
            FileState::Withheld => "withheld".into(),
            FileState::Missing => "missing".into(),
            FileState::Stale => "stale (last-good routes kept)".into(),
            _ => "unknown".into(),
        };
        out.push_str(&format!("  {}: {state}\n", f.project_dir.display()));
    }
    for finding in &report.findings {
        out.push_str(&format!("  - {finding}\n"));
    }
    out
}

/// Add a route to a project's route file, on a branch, pending its PR.
///
/// Why: #10119: a route change needs the owner's approval through a PR.
/// What: see [`edit`]; the route goes last in `[[<channel>.routes]]`.
/// Test: `routes_add_on_branch_writes_logs_and_stays_out_of_effect_10119`,
/// `routes_add_on_default_branch_is_refused_without_approval_10119`,
/// `routes_add_creates_a_missing_file_on_branch_10119`.
pub fn add(home: Option<&Path>, who: &str, req: &RouteAdd) -> Result<RouteChange, RouteEditError> {
    edit(home, who, &req.project, req.channel, &req.name, |doc| {
        insert_route(doc, req)?;
        let mut record = AuditRecord::new(AuditEvent::RouteChanged, "cli_route_add_pending_pr");
        record.to = Some(clip(&req.recipient));
        Ok(record)
    })
}

/// Remove a route from a project's route file, on a branch, pending its PR.
///
/// Test: `routes_remove_on_branch_writes_and_logs_10119`,
/// `routes_remove_unknown_name_is_refused_10119`.
pub fn remove(
    home: Option<&Path>,
    who: &str,
    project: &Path,
    channel: Channel,
    name: &str,
) -> Result<RouteChange, RouteEditError> {
    edit(home, who, project, channel, name, |doc| {
        remove_route(doc, channel, name)?;
        Ok(AuditRecord::new(
            AuditEvent::RouteChanged,
            "cli_route_remove_pending_pr",
        ))
    })
}

/// The shared edit: gate, change, validate, log, then write.
///
/// Why: #10119 Fail-Open Check: a change that is refused, invalid or
/// unlogged must leave the file as it was.
/// What: refuses with no home; refuses a symlinked dir or file; refuses
/// unless `HEAD` is on a branch other than the default one
/// ([`check_default_branch`] answering `NotOnDefaultBranch`); applies `op`
/// with comments kept; parses the result and builds its routes; appends
/// the record (who, project, channel, route, route count); then replaces
/// the file. Any failure returns before the write.
/// Test: `routes_add_unlogged_change_is_not_written_10119`,
/// `routes_add_without_home_is_refused_10119`,
/// `routes_add_through_symlinked_dir_is_refused_10119`.
fn edit(
    home: Option<&Path>,
    who: &str,
    project: &Path,
    channel: Channel,
    name: &str,
    op: impl FnOnce(&mut DocumentMut) -> Result<AuditRecord, RouteEditError>,
) -> Result<RouteChange, RouteEditError> {
    let home = home.ok_or(RouteEditError::NoHome)?;
    let dir = project.join(ROUTES_DIR);
    let file = dir.join(ROUTES_FILE);
    check_kind(&dir, ROUTES_DIR, true)?;
    check_kind(&file, ROUTES_FILE, false)?;
    let current = match std::fs::read_to_string(&file) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(io(&file, &e)),
    };
    let bytes = current.as_deref().unwrap_or_default().as_bytes();
    // #10119: only a branch edit can reach the default branch through a PR.
    let (branch, default_branch) = match check_default_branch(project, bytes) {
        Err(GateError::NotOnDefaultBranch { head, default }) => {
            let branch = head
                .strip_prefix("refs/heads/")
                .unwrap_or(&head)
                .to_string();
            (branch, default)
        }
        Ok(state) => {
            return Err(RouteEditError::OnDefaultBranch {
                default: state.default,
            });
        }
        Err(GateError::NotCommitted { at } | GateError::ContentDiffers { at }) => {
            return Err(RouteEditError::OnDefaultBranch { default: at });
        }
        Err(e) => return Err(RouteEditError::Gate(e)),
    };
    let mut doc = match current.as_deref() {
        Some(text) => text
            .parse::<DocumentMut>()
            .map_err(|e| RouteEditError::Invalid(e.to_string()))?,
        None => "version = 2\n"
            .parse::<DocumentMut>()
            .map_err(|e| RouteEditError::Invalid(e.to_string()))?,
    };
    let mut record = op(&mut doc)?;
    let text = doc.to_string();
    let routes = validate(&text, home)?;
    record.channel = Some(channel.as_str());
    record.route = Some(clip(name));
    record.project = Some(clip(&project.display().to_string()));
    record.author = Some(clip(who));
    record.routes = Some(routes);
    // #10119: logged before written; an unlogged change is not written.
    append(&audit_path(home), std::slice::from_ref(&record)).map_err(RouteEditError::Audit)?;
    write(&dir, &file, &text)?;
    Ok(RouteChange {
        file,
        branch,
        default_branch,
        routes,
    })
}

/// Refuse a symlink, or an entry of the wrong kind; absent is fine.
fn check_kind(path: &Path, what: &'static str, dir: bool) -> Result<(), RouteEditError> {
    let kind = if dir { "directory" } else { "file" };
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(path, &e)),
        Ok(m) if m.file_type().is_symlink() || (dir && !m.is_dir()) || (!dir && !m.is_file()) => {
            Err(RouteEditError::NotRegular { what, kind })
        }
        Ok(_) => Ok(()),
    }
}

/// The loader's own parse and route build over `text`; the route count.
fn validate(text: &str, home: &Path) -> Result<usize, RouteEditError> {
    let file =
        parse_project_file(text, Some(home)).map_err(|e| RouteEditError::Invalid(e.to_string()))?;
    let count = file.routes.len();
    // Rate limits are checked against the host default at load time.
    let routes = file
        .routes
        .into_iter()
        .map(|r| {
            let mut spec = r.spec;
            spec.rate_limit = None;
            spec
        })
        .collect();
    ChannelPolicy::build(PolicySpec {
        rate_limit: None,
        routes,
    })
    .map_err(|e| RouteEditError::Invalid(e.to_string()))?;
    Ok(count)
}

fn insert_route(doc: &mut DocumentMut, req: &RouteAdd) -> Result<(), RouteEditError> {
    let key = req.channel.as_str();
    let not_table = || RouteEditError::Invalid(format!("{key} is not a table"));
    let table = doc
        .entry(key)
        .or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_mut()
        .ok_or_else(not_table)?;
    let routes = table
        .entry("routes")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| {
            RouteEditError::Invalid(format!("{key}.routes is not an array of tables"))
        })?;
    let mut kinds = Array::new();
    for kind in &req.kinds {
        kinds.push(kind.as_str());
    }
    let mut route = Table::new();
    route["name"] = value(req.name.as_str());
    route["recipient"] = value(req.recipient.as_str());
    route["kinds"] = value(kinds);
    routes.push(route);
    Ok(())
}

fn remove_route(doc: &mut DocumentMut, channel: Channel, name: &str) -> Result<(), RouteEditError> {
    let not_found = || RouteEditError::NotFound {
        channel,
        name: name.to_string(),
    };
    let key = channel.as_str();
    let table = doc
        .get_mut(key)
        .and_then(Item::as_table_mut)
        .ok_or_else(not_found)?;
    let routes = table
        .get_mut("routes")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or_else(not_found)?;
    let at = routes
        .iter()
        .position(|t| t.get("name").and_then(Item::as_str) == Some(name))
        .ok_or_else(not_found)?;
    routes.remove(at);
    if routes.is_empty() {
        table.remove("routes");
    }
    if table.is_empty() {
        doc.remove(key);
    }
    Ok(())
}

/// Replace the route file in one rename, mode 0644.
fn write(dir: &Path, file: &Path, text: &str) -> Result<(), RouteEditError> {
    if !dir.exists() {
        std::fs::create_dir(dir).map_err(|e| io(dir, &e))?;
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| io(dir, &e))?;
    tmp.write_all(text.as_bytes()).map_err(|e| io(file, &e))?;
    tmp.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))
        .map_err(|e| io(file, &e))?;
    tmp.persist(file).map_err(|e| io(file, &e.error))?;
    Ok(())
}

fn io(path: &Path, e: &std::io::Error) -> RouteEditError {
    RouteEditError::Io {
        path: path.to_path_buf(),
        reason: e.kind().to_string(),
    }
}
