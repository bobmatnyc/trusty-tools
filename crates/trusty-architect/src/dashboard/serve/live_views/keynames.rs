//! `GET /api/projects/key-names`: the Projects view's Secrets list, names
//! only (the port of `dashboard_keynames.py`, #12717 PR3a-1).
//!
//! Why: every install's Projects view lists, per owner and project, which
//! secret key names exist, and never a value (#10350). The console serves it
//! in-process, so the Python module is ported with the same answer shape.
//! What: [`KeyNames::get`] takes the Projects view's rows, runs
//! `tm secrets list` once per scanned project through a [`KeyRunner`] (cwd =
//! the project root, stdin closed, a [`TIMEOUT_S`] bound, [`MAX_WORKERS`] at a
//! time), and keeps only the lines [`parse_list`] accepts: a vault header, or
//! an indented line whose first word is a valid key name and whose rest is
//! empty or the push-only mark. Every other line is dropped, so a value
//! cannot pass through; the child's stderr is discarded and its stdout text is
//! never returned. The answer groups by GitHub owner and is cached for
//! [`ANSWER_TTL_S`]; a refresh rebuilds it.
//! Test: `parse_list_keeps_names_and_drops_every_other_line`,
//! `key_names_groups_by_owner_and_never_returns_a_value`; the real child runs
//! in `live_key_names_child_has_closed_stdin_and_no_value_is_emitted`.

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::EnvFn;
use crate::clock::Clock;
use crate::dashboard::views::{ViewsError, dict, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{get, truthy};

/// `ANSWER_TTL_S`.
pub const ANSWER_TTL_S: f64 = 60.0;
/// `TIMEOUT_S`: how long one `tm secrets list` may run.
pub const TIMEOUT_S: u64 = 30;
/// `MAX_WORKERS`.
pub const MAX_WORKERS: usize = 4;
/// `NONE_KEY`: the group of a project with no owner.
const NONE_KEY: &str = "~none";
/// `PUSH_ONLY`.
const PUSH_ONLY: &str = "(push-only for agents)";
/// `UNPARSEABLE`.
const UNPARSEABLE: &str = "Not listed: `tm secrets list` printed no project vault, so its output could not be read. Run it in the project folder to see why.";

/// The error of a project whose worker slot was poisoned or left empty.
const SLOT_LOST: &str =
    "Not listed: the listing of this project failed inside the console. Refresh to try again.";

/// `tm secrets list` run in a project root: `(exit status, stdout)`;
/// `(None, "")` when tm cannot be started or times out.
pub type KeyRunner = Arc<dyn Fn(&str) -> (Option<i32>, String) + Send + Sync>;

/// The real runner: `$TM_BIN` (else `tm`) `secrets list`, cwd `root`, stdin
/// closed, [`TIMEOUT_S`] bound. Its stderr is captured and dropped.
pub fn system_runner(env: EnvFn) -> KeyRunner {
    Arc::new(move |root: &str| {
        let bin = env("TM_BIN")
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| "tm".to_owned());
        let mut cmd = Command::new(bin);
        cmd.args(["secrets", "list"]).current_dir(root);
        match crate::process::run_bounded(cmd, Duration::from_secs(TIMEOUT_S)) {
            Ok(done) => (
                Some(exit_status(&done.status)),
                String::from_utf8_lossy(&done.stdout).into_owned(),
            ),
            Err(_) => (None, String::new()),
        }
    })
}

/// Python's `returncode`: the code, or `-signal`.
fn exit_status(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|s| -s))
        .unwrap_or(-1)
}

/// One key line: the name and whether it is push-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    /// The key name.
    pub name: String,
    /// The `(push-only for agents)` mark was present.
    pub push_only: bool,
}

/// One vault of `tm secrets list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vault {
    /// The vault label.
    pub vault: String,
    /// `true` for an `(Owner)` vault, `false` for `(Project)`.
    pub owner: bool,
    /// Its key names.
    pub names: Vec<Name>,
}

/// `KEY_NAME.fullmatch`: `[A-Za-z0-9][A-Za-z0-9_.-]{0,255}`.
fn key_name(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.len() <= 256
        && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// `VAULT_LINE`: `<vault> (Project):` or `<vault> (Owner):`, `<vault>` having no whitespace.
fn vault_header(line: &str) -> Option<(String, bool)> {
    let t = line.trim();
    for (tail, owner) in [(" (Project):", false), (" (Owner):", true)] {
        if let Some(v) = t.strip_suffix(tail)
            && !v.is_empty()
            && !v.chars().any(char::is_whitespace)
        {
            return Some((v.to_owned(), owner));
        }
    }
    None
}

/// `parse_list(text)`: the vaults and key names of `tm secrets list` output.
///
/// Why: this is the one place text from the child becomes data; a value line
/// must never survive it.
/// What: as the module doc says; lines before the first header are dropped.
/// Test: `parse_list_keeps_names_and_drops_every_other_line`.
pub fn parse_list(out: &str) -> Vec<Vault> {
    let mut vaults: Vec<Vault> = Vec::new();
    for line in out.lines() {
        if !line.starts_with(' ')
            && let Some((vault, owner)) = vault_header(line)
        {
            vaults.push(Vault {
                vault,
                owner,
                names: Vec::new(),
            });
            continue;
        }
        let Some(cur) = vaults.last_mut() else {
            continue;
        };
        if !line.starts_with("  ") {
            continue;
        }
        let body = line.trim();
        let (name, rest) = body.split_once(' ').unwrap_or((body, ""));
        let rest = rest.trim();
        if key_name(name) && (rest.is_empty() || rest == PUSH_ONLY) {
            cur.names.push(Name {
                name: name.to_owned(),
                push_only: rest == PUSH_ONLY,
            });
        }
    }
    vaults
}

fn names_value(names: &[Name]) -> PyValue {
    PyValue::List(
        names
            .iter()
            .map(|n| {
                dict(vec![
                    ("name", text(&n.name)),
                    ("push_only", PyValue::Bool(n.push_only)),
                ])
            })
            .collect(),
    )
}

/// One project's row and the owner vaults it reported.
type ProjectEntry = (PyValue, Vec<Vault>);

/// One project's answer row: its id, its label (else the id), and the
/// listing fields.
fn project_row(p: &PyValue, vault: PyValue, names: PyValue, error: PyValue) -> PyValue {
    let id = get(p, "id").cloned().unwrap_or(PyValue::Null);
    let label = get(p, "label")
        .filter(|l| truthy(l))
        .cloned()
        .unwrap_or_else(|| id.clone());
    dict(vec![
        ("id", id),
        ("label", label),
        ("vault", vault),
        ("names", names),
        ("error", error),
    ])
}

/// One project's error [`ProjectEntry`]: no vault, no names, `msg`.
fn fail_entry(p: &PyValue, msg: String) -> ProjectEntry {
    (
        project_row(p, PyValue::Null, PyValue::List(Vec::new()), text(msg)),
        Vec::new(),
    )
}

/// The worker slot's [`ProjectEntry`], else [`SLOT_LOST`] as the project's
/// error row.
///
/// Why: a poisoned or empty slot must not drop the project from the answer.
/// What: every project in `build` maps to exactly one row through here.
/// Test: `poisoned_or_empty_slot_yields_the_project_error_row`.
fn slot_entry(p: &PyValue, slot: Mutex<Option<ProjectEntry>>) -> ProjectEntry {
    match slot.into_inner() {
        Ok(Some(entry)) => entry,
        // #12717: a poisoned or unfilled slot is reported, never skipped.
        Ok(None) | Err(_) => fail_entry(p, SLOT_LOST.into()),
    }
}

/// Builds one project's [`ProjectEntry`].
fn project_entry(p: &PyValue, runner: &KeyRunner) -> ProjectEntry {
    let row = |vault: PyValue, names: PyValue, error: PyValue| project_row(p, vault, names, error);
    let fail = |msg: String| fail_entry(p, msg);
    if !get(p, "scanned").is_some_and(truthy) {
        return fail("Not listed: this project's folder was not found on this machine.".into());
    }
    let root = match get(p, "root") {
        Some(PyValue::Str(r)) => r.as_str(),
        _ => "",
    };
    let (rc, out) = if root.is_empty() {
        (None, String::new())
    } else {
        runner(root)
    };
    match rc {
        None => fail("Not listed: tm could not be run (not on PATH, or it timed out).".into()),
        Some(n) if n != 0 => fail(format!(
            "Not listed: `tm secrets list` exited {n}. Run it in the project folder for the reason."
        )),
        Some(_) => {
            let mut project: Option<Vault> = None;
            let mut owners = Vec::new();
            for v in parse_list(&out) {
                if !v.owner && project.is_none() {
                    project = Some(v);
                } else if v.owner {
                    owners.push(v);
                }
            }
            match project {
                Some(v) => (
                    row(text(&v.vault), names_value(&v.names), PyValue::Null),
                    owners,
                ),
                None => fail(UNPARSEABLE.into()),
            }
        }
    }
}

/// `dashboard_projects.key_label(label)`'s owner: the part before `/` of an
/// `owner/repo` label.
fn label_owner(label: &str) -> Option<&str> {
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    };
    let (owner, repo) = label.split_once('/')?;
    (ok(owner) && ok(repo)).then_some(owner)
}

/// `row_owner(p)`: the GitHub owner, else the owner of an `owner/repo` label.
fn row_owner(p: &PyValue) -> Option<String> {
    let s = |k: &str| match get(p, k) {
        Some(PyValue::Str(v)) => Some(v.as_str()),
        _ => None,
    };
    if let Some(o) = get(p, "owner").filter(|o| truthy(o))
        && !get(p, "no_github_url").is_some_and(truthy)
        && let PyValue::Str(o) = o
    {
        return Some(o.clone());
    }
    let (label, id) = (s("label")?, s("id"));
    (Some(label) != id)
        .then(|| label_owner(label))
        .flatten()
        .map(str::to_owned)
}

struct Group {
    key: String,
    vaults: Vec<(String, Vec<Name>)>,
    projects: Vec<PyValue>,
}

fn sort_text(v: Option<&PyValue>) -> String {
    match v {
        Some(PyValue::Str(s)) => s.to_lowercase(),
        _ => String::new(),
    }
}

/// `build(projects, runner)`: `{"owners": [...]}`; projects are listed
/// [`MAX_WORKERS`] at a time.
fn build(projects: &[&PyValue], runner: &KeyRunner) -> PyValue {
    let slots: Vec<Mutex<Option<ProjectEntry>>> =
        projects.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..MAX_WORKERS.min(projects.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(p) = projects.get(i) else { break };
                    let entry = project_entry(p, runner);
                    if let Ok(mut slot) = slots[i].lock() {
                        *slot = Some(entry);
                    }
                }
            });
        }
    });
    let mut groups: Vec<Group> = Vec::new();
    for (p, slot) in projects.iter().zip(slots) {
        let (row, owner_vaults) = slot_entry(p, slot);
        let key = row_owner(p).unwrap_or_else(|| NONE_KEY.to_owned());
        let at = match groups.iter().position(|g| g.key == key) {
            Some(i) => i,
            None => {
                groups.push(Group {
                    key,
                    vaults: Vec::new(),
                    projects: Vec::new(),
                });
                groups.len() - 1
            }
        };
        let g = &mut groups[at];
        g.projects.push(row);
        for v in owner_vaults {
            if g.vaults.iter().all(|(name, _)| *name != v.vault) {
                g.vaults.push((v.vault, v.names));
            }
        }
    }
    for g in &mut groups {
        g.projects
            .sort_by_key(|r| (sort_text(get(r, "label")), sort_text(get(r, "id"))));
    }
    groups.sort_by_key(|g| (g.key == NONE_KEY, g.key.to_lowercase()));
    let owners = groups
        .into_iter()
        .map(|g| {
            let none = g.key == NONE_KEY;
            dict(vec![
                ("key", text(&g.key)),
                ("owner", if none { PyValue::Null } else { text(&g.key) }),
                (
                    "vaults",
                    PyValue::List(
                        g.vaults
                            .iter()
                            .map(|(v, n)| dict(vec![("vault", text(v)), ("names", names_value(n))]))
                            .collect(),
                    ),
                ),
                ("projects", PyValue::List(g.projects)),
            ])
        })
        .collect();
    dict(vec![("owners", PyValue::List(owners))])
}

/// The cached key-names answer (`KeyNamesView`).
///
/// Why: `tm secrets list` per project is slow, so the answer is kept
/// [`ANSWER_TTL_S`]; the lock also serializes rebuilds, as the Python's did.
/// Test: `key_names_cache_serves_within_the_ttl_and_refresh_rebuilds`.
pub struct KeyNames {
    runner: KeyRunner,
    clock: Arc<dyn Clock + Send + Sync>,
    cache: Mutex<Option<(f64, String)>>,
}

impl KeyNames {
    /// A view that runs `runner` and reads time from `clock`.
    pub fn new(runner: KeyRunner, clock: Arc<dyn Clock + Send + Sync>) -> Self {
        Self {
            runner,
            clock,
            cache: Mutex::new(None),
        }
    }

    /// The answer as `json.dumps` text; `projects` is the Projects view's
    /// answer (`get({})`), read only when the cache is stale or `refresh`.
    ///
    /// # Errors
    /// The Projects answer failed or is not JSON, or the cache lock is poisoned.
    pub fn get(
        &self,
        projects: &dyn Fn() -> Result<String, ViewsError>,
        refresh: bool,
    ) -> Result<String, ViewsError> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| ViewsError::new("RuntimeError", "key-names cache lock poisoned"))?;
        let now = self.clock.now_unix();
        if !refresh
            && let Some((at, body)) = cache.as_ref()
            && now - at < ANSWER_TTL_S
        {
            return Ok(body.clone());
        }
        let raw = projects()?;
        let pv = loads(&raw).map_err(|e| ViewsError::new("JSONDecodeError", e.py_str()))?;
        let rows: Vec<&PyValue> = match get(&pv, "projects") {
            Some(PyValue::List(l)) => l
                .iter()
                .filter(|p| get(p, "id").is_some_and(truthy))
                .collect(),
            _ => Vec::new(),
        };
        let PyValue::Dict(mut pairs) = build(&rows, &self.runner) else {
            return Err(ViewsError::new(
                "TypeError",
                "key-names answer is not a dict",
            ));
        };
        pairs.push((
            "registry_error".to_owned(),
            get(&pv, "registry_error").cloned().unwrap_or(PyValue::Null),
        ));
        pairs.push((
            "at".to_owned(),
            text(crate::classify::alerts::iso(now.floor())),
        ));
        let body = crate::pyval::dumps(&PyValue::Dict(pairs), None, true);
        *cache = Some((now, body.clone()));
        Ok(body)
    }
}

#[cfg(test)]
#[path = "keynames_tests.rs"]
mod tests;
