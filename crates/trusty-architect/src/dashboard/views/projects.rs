//! `dashboard_projects.py`: the Projects nav's data, `GET /api/projects` (#12299).
//!
//! Why: the Projects nav lists exactly the tm-registered projects, with their
//! roots, the live tmux sessions inside them, and what the disk scan finds;
//! archived or decommissioned projects move to their own list.
//! What: [`ProjectsView`] holds the injected sources (registry, doc
//! allowlist, tmux runner, lifecycle state, clock, home), a 10 s answer
//! cache and a 120 s per-root scan cache. [`ProjectsView::get`] joins them:
//! one row per registered project not hidden by the lifecycle, sorted by
//! label; an unreadable registry is `registry_error` with an empty list.
//! [`tmux_panes`] reads `tmux list-panes -a` through the runner (3 s bound);
//! a missing tmux, a timeout or a non-zero exit is no sessions. Read-only.
//! Test: `projects_matches_python_goldens` (`tests/views_parity.rs`),
//! `answer_and_scan_caches_follow_the_clock`.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::Value;

use super::projects_scan::{agents_info, config_info, forbidden, stack_info};
use super::{ViewsError, dict, dumps, get_attr, opt_text, text};
use crate::lifecycle::Row;
use crate::lifecycle::pyos::{inside, realpath};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, truthy};

/// Seconds a root's disk scan is reused.
pub const SCAN_TTL_S: f64 = 120.0;
/// Seconds a whole answer is reused.
pub const ANSWER_TTL_S: f64 = 10.0;
/// The `list-panes` format: seven tab-separated fields.
pub const TMUX_FMT: &str = "#{session_name}\t#{window_id}\t#{pane_id}\t#{pane_current_path}\t#{pane_current_command}\t#{session_attached}\t#{window_activity}";
const HIDDEN: [&str; 2] = ["archived", "decommissioned"];

/// What one tmux run gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxOutcome {
    /// It ran: the exit code and raw stdout.
    Ran {
        /// Exit code.
        code: i32,
        /// Stdout bytes.
        stdout: Vec<u8>,
    },
    /// It could not start, or passed the 3 s bound (`OSError`, `SubprocessError`).
    Failed,
}

/// The real runner: `tmux <args>` with a 3 s bound.
pub fn system_tmux(args: &[&str]) -> TmuxOutcome {
    let mut cmd = std::process::Command::new("tmux");
    cmd.args(args);
    match crate::process::run_bounded(cmd, std::time::Duration::from_secs(3)) {
        Ok(f) => TmuxOutcome::Ran {
            code: f.status.code().unwrap_or(-1),
            stdout: f.stdout,
        },
        Err(_) => TmuxOutcome::Failed,
    }
}

type Panes = Vec<(String, bool, Vec<PyValue>)>;

/// `int(s)` as Python reads a decimal string.
fn py_int(s: &str) -> Option<i64> {
    let s = crate::pystr::strip(s);
    let (neg, body) = match s.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let ok =
        !body.is_empty() && !body.starts_with('_') && !body.ends_with('_') && !body.contains("__");
    let digits: Option<Vec<u32>> = body
        .chars()
        .filter(|c| *c != '_')
        .map(crate::pystr::digit_value)
        .collect();
    let n = digits?
        .into_iter()
        .try_fold(0i64, |a, d| a.checked_mul(10)?.checked_add(i64::from(d)))?;
    ok.then_some(if neg { -n } else { n })
}

/// `_iso(epoch)`: ISO UTC seconds, or `None` when it is not an integer.
fn iso(epoch: &str) -> Option<String> {
    let n = py_int(epoch)?;
    chrono::DateTime::from_timestamp(n, 0).map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// `tmux_panes(run)`: `[(session, attached, panes)]` in tmux order.
///
/// # Errors
/// Stdout that is not UTF-8 (`UnicodeDecodeError` escapes the Python too).
fn tmux_panes(run: &dyn Fn(&[&str]) -> TmuxOutcome) -> Result<Panes, ViewsError> {
    let TmuxOutcome::Ran { code, stdout } = run(&["list-panes", "-a", "-F", TMUX_FMT]) else {
        return Ok(Vec::new());
    };
    let out = std::str::from_utf8(&stdout).map_err(|e| {
        ViewsError::new(
            "UnicodeDecodeError",
            crate::pyjson_file::decode_error(&stdout, &e),
        )
    })?;
    let mut panes: Panes = Vec::new();
    if code != 0 {
        return Ok(panes);
    }
    let out = crate::writers::universal_newlines(out.to_owned());
    for line in crate::pystr::splitlines(&out) {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 7 || f[0].is_empty() || f[3].is_empty() {
            continue;
        }
        let pos = match panes.iter().position(|(s, _, _)| s == f[0]) {
            Some(p) => p,
            None => {
                panes.push((f[0].to_owned(), false, Vec::new()));
                panes.len() - 1
            }
        };
        let e = &mut panes[pos];
        e.1 = e.1 || !matches!(f[5], "0" | "");
        e.2.push(dict(vec![
            ("window", text(f[1])),
            ("pane", text(f[2])),
            ("path", text(f[3])),
            ("command", text(f[4])),
            ("activity", opt_text(iso(f[6]).as_deref())),
        ]));
    }
    Ok(panes)
}

fn s<'a>(v: &'a PyValue, key: &str) -> &'a str {
    match get(v, key) {
        Some(PyValue::Str(x)) => x,
        _ => "",
    }
}

/// `sessions_in(roots, panes, sess_ids)`: sessions with a pane inside a root.
fn sessions_in(roots: &[String], panes: &Panes, ids: &PyValue, home: &str) -> Vec<PyValue> {
    let real: Vec<String> = roots
        .iter()
        .filter(|r| !r.is_empty() && !forbidden(r, home))
        .map(|r| realpath(r))
        .collect();
    let mut hit: Vec<(String, PyValue)> = Vec::new();
    for (name, attached, list) in panes {
        let inner: Vec<PyValue> = list
            .iter()
            .filter(|p| {
                let path = s(p, "path");
                !forbidden(path, home) && real.iter().any(|r| inside(r, &realpath(path)))
            })
            .cloned()
            .collect();
        if inner.is_empty() {
            continue;
        }
        let newest = inner
            .iter()
            .map(|p| s(p, "activity"))
            .filter(|a| !a.is_empty())
            .max();
        let row = dict(vec![
            ("name", text(name.clone())),
            ("id", get(ids, name).cloned().unwrap_or(PyValue::Null)),
            ("attached", PyValue::Bool(*attached)),
            ("activity", opt_text(newest)),
            ("panes", PyValue::List(inner.into_iter().take(8).collect())),
        ]);
        hit.push((name.clone(), row));
    }
    hit.sort_by(|a, b| a.0.cmp(&b.0));
    hit.into_iter().map(|h| h.1).collect()
}

/// One `project_rows` row.
struct ProjRow {
    id: String,
    label: String,
    no_url: bool,
    registered: Option<String>,
    roots: Vec<String>,
    root: Option<String>,
    owner: Option<String>,
    repo: Option<String>,
    doc: Option<String>,
}

/// `project_rows(registry, allow)`: one row per registered project, sorted by label.
fn project_rows(registry: &[Row], allow: &[(String, String)]) -> Vec<ProjRow> {
    let mut rows: Vec<ProjRow> = registry
        .iter()
        .map(|r| {
            let owner = r.owner.clone().filter(|o| !o.is_empty());
            let repo = r.repo.clone().filter(|o| !o.is_empty());
            let label = match (&owner, &repo) {
                (Some(o), Some(p)) => format!("{o}/{p}"),
                _ => r.name.clone(),
            };
            ProjRow {
                id: r.name.clone(),
                no_url: owner.is_none() || repo.is_none(),
                label,
                registered: r.path.clone(),
                roots: Vec::new(),
                root: r.path.clone(),
                owner: r.owner.clone(),
                repo: r.repo.clone(),
                doc: None,
            }
        })
        .collect();
    for (name, root) in allow {
        let low = name.to_lowercase();
        let Some(row) = rows.iter_mut().rev().find(|r| r.id.to_lowercase() == low) else {
            continue;
        };
        row.doc = Some(name.clone());
        let same = row
            .registered
            .as_deref()
            .filter(|p| !p.is_empty())
            .is_some_and(|p| realpath(p) == realpath(root));
        if !same {
            row.roots.push(root.clone());
            row.root = row.roots.first().cloned();
        }
    }
    rows.sort_by(|a, b| {
        (a.label.to_lowercase(), a.id.to_lowercase())
            .cmp(&(b.label.to_lowercase(), b.id.to_lowercase()))
    });
    rows
}

fn json_py(v: &Value) -> PyValue {
    match v {
        Value::Null => PyValue::Null,
        Value::Bool(b) => PyValue::Bool(*b),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => PyValue::Int(PyInt::Small(i)),
            (None, _) if n.is_u64() => PyValue::Int(PyInt::Big(n.to_string())),
            (None, f) => PyValue::Float(f.unwrap_or(0.0)),
        },
        Value::String(s) => text(s.clone()),
        Value::Array(a) => PyValue::List(a.iter().map(json_py).collect()),
        Value::Object(o) => PyValue::Dict(o.iter().map(|(k, v)| (k.clone(), json_py(v))).collect()),
    }
}

/// A tmux runner: `run(args)` for `tmux <args>`.
pub type TmuxRunner = Box<dyn Fn(&[&str]) -> TmuxOutcome + Send + Sync>;
/// The lifecycle state's `projects` entries, in file order.
pub type LifecycleSource = Box<dyn Fn() -> Result<Vec<(String, Value)>, ViewsError> + Send + Sync>;

/// The sources a [`ProjectsView`] reads; each is called once per uncached answer.
pub struct ProjectsSources {
    /// `registered_projects()`; an error is shown as `registry_error`.
    pub registry: Box<dyn Fn() -> Result<Vec<Row>, ViewsError> + Send + Sync>,
    /// The doc allowlist `{name: root}`, in order.
    pub allow: Box<dyn Fn() -> Vec<(String, String)> + Send + Sync>,
    /// The tmux runner (see [`system_tmux`]).
    pub tmux: TmuxRunner,
    /// `project_lifecycle.load_state()["projects"]`, in file order.
    pub lifecycle: LifecycleSource,
    /// Epoch seconds.
    pub clock: Box<dyn Fn() -> f64 + Send + Sync>,
    /// The home directory `forbidden` measures from.
    pub home: String,
}

struct Cache {
    answer: Option<(f64, PyValue)>,
    scans: HashMap<(String, Option<String>), (f64, PyValue)>,
}

/// `ProjectsView`: the sources plus the answer and scan caches.
pub struct ProjectsView {
    src: ProjectsSources,
    cache: Mutex<Cache>,
}

impl ProjectsView {
    /// A view over `src` with empty caches.
    pub fn new(src: ProjectsSources) -> Self {
        Self {
            src,
            cache: Mutex::new(Cache {
                answer: None,
                scans: HashMap::new(),
            }),
        }
    }

    /// `invalidate()`: the next [`get`](Self::get) builds a fresh answer.
    pub fn invalidate(&self) {
        if let Ok(mut c) = self.cache.lock() {
            c.answer = None;
        }
    }

    /// `get(sess_ids)` as JSON text; `session_ids` is the dumped `{name: doc id}`.
    ///
    /// # Errors
    /// What the Python lets escape: a lifecycle state that cannot be read, a
    /// manifest of the wrong shape, tmux output that is not UTF-8, or
    /// `session_ids` that is not a JSON object.
    pub fn get(&self, session_ids: &str) -> Result<String, ViewsError> {
        let ids = match crate::pyjson_load::loads(session_ids) {
            Ok(d @ PyValue::Dict(_)) => d,
            Ok(_) => return Err(ViewsError::new("TypeError", "session ids are not a dict")),
            Err(e) => return Err(ViewsError::new("JSONDecodeError", e.py_str())),
        };
        let mut c = self
            .cache
            .lock()
            .map_err(|_| ViewsError::new("RuntimeError", "projects cache lock poisoned"))?;
        let now = (self.src.clock)();
        if let Some((at, v)) = &c.answer
            && now - at < ANSWER_TTL_S
        {
            return Ok(dumps(v));
        }
        let (reg, err) = match (self.src.registry)() {
            Ok(r) => (r, PyValue::Null),
            Err(e) => (Vec::new(), text(format!("{}: {}", e.class, e.message))),
        };
        let allow = (self.src.allow)();
        let panes = tmux_panes(&*self.src.tmux)?;
        let lifecycle = (self.src.lifecycle)()?;
        let mut val = self.build(&mut c.scans, &reg, &allow, &panes, &ids, &lifecycle)?;
        if let PyValue::Dict(p) = &mut val {
            p.push(("registry_error".to_owned(), err));
        }
        let text = dumps(&val);
        c.answer = Some(((self.src.clock)(), val));
        Ok(text)
    }

    fn scan(
        &self,
        scans: &mut HashMap<(String, Option<String>), (f64, PyValue)>,
        root: &str,
        doc: Option<&str>,
    ) -> Result<PyValue, ViewsError> {
        let key = (root.to_owned(), doc.map(str::to_owned));
        if let Some((at, v)) = scans.get(&key)
            && (self.src.clock)() - at < SCAN_TTL_S
        {
            return Ok(v.clone());
        }
        let home = &self.src.home;
        let val = dict(vec![
            ("stack", PyValue::List(stack_info(root, home)?)),
            ("config", PyValue::List(config_info(root, doc, home))),
            ("agents", PyValue::List(agents_info(root, home))),
        ]);
        scans.insert(key, ((self.src.clock)(), val.clone()));
        Ok(val)
    }

    /// `build(...)`: `{"projects": [...], "archived": [...]}`.
    fn build(
        &self,
        scans: &mut HashMap<(String, Option<String>), (f64, PyValue)>,
        registry: &[Row],
        allow: &[(String, String)],
        panes: &Panes,
        ids: &PyValue,
        lifecycle: &[(String, Value)],
    ) -> Result<PyValue, ViewsError> {
        let lc: Vec<(String, PyValue)> = lifecycle
            .iter()
            .map(|(k, v)| (k.clone(), json_py(v)))
            .collect();
        let lc_dict = PyValue::Dict(lc.clone());
        let mut kept = Vec::new();
        for r in registry {
            let entry = get(&lc_dict, &r.name).filter(|v| truthy(v));
            let state = match entry {
                Some(e) => get_attr(e, "state")?,
                None => None,
            };
            if !matches!(state, Some(PyValue::Str(st)) if HIDDEN.contains(&st.as_str())) {
                kept.push(r.clone());
            }
        }
        let home = &self.src.home;
        let mut out = Vec::new();
        for row in project_rows(&kept, allow) {
            let root = row.root.clone().unwrap_or_default();
            let ok =
                !root.is_empty() && !forbidden(&root, home) && std::path::Path::new(&root).is_dir();
            let scan = if ok {
                self.scan(scans, &root, row.doc.as_deref())?
            } else {
                dict(vec![
                    ("stack", PyValue::List(Vec::new())),
                    ("config", PyValue::List(Vec::new())),
                    ("agents", PyValue::List(Vec::new())),
                ])
            };
            let all: Vec<String> = row
                .registered
                .iter()
                .chain(&row.roots)
                .filter(|x| !x.is_empty())
                .cloned()
                .collect();
            let sessions = if ok {
                sessions_in(&all, panes, ids, home)
            } else {
                Vec::new()
            };
            let mut fields = vec![
                ("id", text(row.id)),
                ("label", text(row.label)),
                ("no_github_url", PyValue::Bool(row.no_url)),
                ("registered_path", opt_text(row.registered.as_deref())),
                (
                    "roots",
                    PyValue::List(row.roots.into_iter().map(text).collect()),
                ),
                ("root", opt_text(row.root.as_deref())),
                ("owner", opt_text(row.owner.as_deref())),
                ("repo", opt_text(row.repo.as_deref())),
                ("scanned", PyValue::Bool(ok)),
                ("sessions", PyValue::List(sessions)),
            ];
            for k in ["stack", "config", "agents"] {
                fields.push((k, get(&scan, k).cloned().unwrap_or(PyValue::Null)));
            }
            out.push(dict(fields));
        }
        Ok(dict(vec![
            ("projects", PyValue::List(out)),
            ("archived", PyValue::List(archived(&lc)?)),
        ]))
    }
}

/// The `archived` list: hidden lifecycle entries sorted by label.
fn archived(lc: &[(String, PyValue)]) -> Result<Vec<PyValue>, ViewsError> {
    let mut keyed = Vec::new();
    for (alias, v) in lc {
        let label = super::truthy_or(get_attr(v, "label")?);
        let key = match label {
            None => alias.to_lowercase(),
            Some(PyValue::Str(l)) => l.to_lowercase(),
            Some(other) => {
                return Err(ViewsError::new(
                    "AttributeError",
                    format!(
                        "'{}' object has no attribute 'lower'",
                        crate::pyval::type_name(other)
                    ),
                ));
            }
        };
        keyed.push((key, alias, v));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let f = |v: &PyValue, k: &str| get(v, k).cloned().unwrap_or(PyValue::Null);
    Ok(keyed
        .into_iter()
        .filter(|(_, _, v)| matches!(get(v, "state"), Some(PyValue::Str(st)) if HIDDEN.contains(&st.as_str())))
        .map(|(_, alias, v)| {
            let label = super::truthy_or(get(v, "label")).cloned().unwrap_or_else(|| text(alias.clone()));
            dict(vec![
                ("id", text(alias.clone())),
                ("label", label),
                ("owner", f(v, "owner")),
                ("repo", f(v, "repo")),
                ("state", f(v, "state")),
                ("archived_root", f(v, "archived_root")),
                ("original_root", f(v, "original_root")),
                ("at", f(v, "at")),
            ])
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answer_and_scan_caches_follow_the_clock() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let cargo = format!("{root}/p/Cargo.toml");
        std::fs::create_dir_all(format!("{root}/p")).unwrap();
        std::fs::write(&cargo, "[package]\nname = \"one\"\n").unwrap();
        let now = Arc::new(Mutex::new(1000.0_f64));
        let clock = Arc::clone(&now);
        let reg_root = root.clone();
        let view = ProjectsView::new(ProjectsSources {
            registry: Box::new(move || {
                Ok(vec![Row {
                    name: "p".into(),
                    path: Some(format!("{reg_root}/p")),
                    owner: None,
                    repo: None,
                }])
            }),
            allow: Box::new(Vec::new),
            tmux: Box::new(|_| TmuxOutcome::Failed),
            lifecycle: Box::new(|| Ok(Vec::new())),
            clock: Box::new(move || *clock.lock().unwrap()),
            home: format!("{root}/home"),
        });
        let name_at = |t: f64| {
            *now.lock().unwrap() = t;
            let v: Value = serde_json::from_str(&view.get("{}").unwrap()).unwrap();
            v["projects"][0]["stack"][0]["name"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(name_at(1000.0), "one");
        std::fs::write(&cargo, "[package]\nname = \"two\"\n").unwrap();
        assert_eq!(name_at(1009.0), "one", "answer cached for 10 s");
        assert_eq!(name_at(1011.0), "one", "scan cached for 120 s");
        assert_eq!(name_at(1121.0), "two", "scan expired");
        std::fs::write(&cargo, "[package]\nname = \"three\"\n").unwrap();
        view.invalidate();
        assert_eq!(
            name_at(1122.0),
            "two",
            "invalidate drops the answer, not the scan"
        );
    }

    #[test]
    fn py_int_reads_like_python_int() {
        assert_eq!(py_int(" 12 "), Some(12));
        assert_eq!(py_int("1_0"), Some(10));
        assert_eq!(py_int("-3"), Some(-3));
        for bad in ["", "1__0", "_1", "x", "1.5"] {
            assert_eq!(py_int(bad), None, "{bad:?}");
        }
    }
}
