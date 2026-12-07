//! `task_ingest.Resolver`: the task a stored LLM message is credited to.
//!
//! Why: a subagent whose prompt names no known task, or whose hand-back
//! does not confirm the task it was dispatched for, must never be credited
//! to a task (aq-Tab@1123); everything else resolves through
//! `map_to_architect`.
//! What: [`Resolver::known`], [`Resolver::stops`] (the tm hook's
//! `subagent_task` events from the Architect ledger and the watched project
//! ledgers, newest per dispatch), [`Resolver::handback`] and
//! [`Resolver::resolve`] (`(task_id, column, src)`), and [`Resolver::sig`],
//! the context signature whose change re-resolves stored rows. Reads only;
//! the ingest's writes live in `ingest`.
//! Test: `resolver_matches_python` (tests/tasks_track_part2.rs),
//! `ingest_file_matches_python` (tests/tasks_track_ingest.rs).
// #12292: W3d1 part 2.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::dash_ctx::{Ctx, tm_for};

/// A subagent with no valid task id.
pub const UNVERIFIED: &str = "unverified";
/// A dispatch whose subagent returned no pulse line.
pub const MISSING: &str = "missing";
/// A dispatch whose subagent returned another task id.
pub const MISMATCH: &str = "mismatch";
/// `files.ret` of a final line that starts `Task:` but breaks the grammar.
pub const MALFORMED: &str = "~";

/// The sorted directories `dir/*` (no hidden names, as `glob` reads `*`).
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.retain(|p| {
        p.is_dir()
            && !p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
    });
    v.sort();
    v
}

/// `datg/log*.jsonl` and `datg/*/log*.jsonl` under one checkout.
fn datg_logs(checkout: &Path, out: &mut Vec<PathBuf>) {
    let datg = checkout.join(".trusty-mpm").join("datg");
    for d in std::iter::once(datg.clone()).chain(subdirs(&datg)) {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("log") && n.ends_with(".jsonl") {
                out.push(e.path());
            }
        }
    }
}

/// The resolution context of one ingest run.
#[derive(Debug, Clone)]
pub struct Resolver {
    /// `make_ctx`'s answer.
    pub ctx: Ctx,
    il_dir: PathBuf,
    repos_root: PathBuf,
    ws: BTreeMap<String, String>,
    arch: String,
    stops: Option<BTreeMap<String, Value>>,
}

impl Resolver {
    /// `Resolver(store, il_dir)` with its inputs injected: `ws` is
    /// `tm_workspaces()`, `arch` the encoded Architect checkout path,
    /// `repos_root` the watched checkouts' root.
    pub fn new(
        ctx: Ctx,
        il_dir: &Path,
        repos_root: &Path,
        ws: BTreeMap<String, String>,
        arch: &str,
    ) -> Self {
        Self {
            ctx,
            il_dir: il_dir.to_path_buf(),
            repos_root: repos_root.to_path_buf(),
            ws,
            arch: arch.to_owned(),
            stops: None,
        }
    }

    /// `tm(project)`: the project's tm session, `tm-architect` for the
    /// Architect's own checkout, else `""`.
    pub fn tm(&self, project: &str) -> String {
        let t = tm_for(project, &self.ws);
        if t.is_empty() && project == self.arch {
            return "tm-architect".to_owned();
        }
        t
    }

    /// `known(task)`: a live column, a dashboard T item, or any ledger task.
    pub fn known(&self, task: Option<&str>) -> bool {
        task.is_some_and(|t| {
            !t.is_empty()
                && (self.ctx.index.contains_key(t)
                    || self.ctx.titems.contains_key(t)
                    || self.ctx.tl_ids.contains(t))
        })
    }

    /// `stops()`: `{dispatch tool_use_id: newest subagent_task event}`, read once.
    pub fn stops(&mut self) -> &BTreeMap<String, Value> {
        if self.stops.is_none() {
            let mut paths = Vec::new();
            datg_logs(&self.il_dir, &mut paths);
            for a in subdirs(&self.repos_root) {
                datg_logs(&a, &mut paths);
                for b in subdirs(&a) {
                    datg_logs(&b, &mut paths);
                }
            }
            paths.sort();
            paths.dedup();
            let mut stops = BTreeMap::new();
            for p in paths {
                let Ok(bytes) = std::fs::read(&p) else {
                    continue;
                };
                for ln in bytes.split(|b| *b == b'\n') {
                    if !ln.windows(15).any(|w| w == b"\"subagent_task\"") {
                        continue;
                    }
                    let Ok(e) = serde_json::from_slice::<Value>(ln) else {
                        continue;
                    };
                    let tuid = e
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    if let (Some("subagent_task"), Some(t)) =
                        (e.get("kind").and_then(Value::as_str), tuid)
                    {
                        stops.insert(t.to_owned(), e.clone());
                    }
                }
            }
            self.stops = Some(stops);
        }
        self.stops.get_or_insert_with(BTreeMap::new)
    }

    /// Why: `Resolver.sig`: a change in the open columns, routes, goals,
    /// ledger incarnations or Rust stop verdicts re-resolves the stored window.
    /// What: SHA-1 of `json.dumps([sorted index keys, {session: [column
    /// ids]}, sorted goal_of items, sorted T-item ids, sorted (id, open,
    /// close or 0), sorted (tool_use_id, json.dumps(event))], sort_keys=True)`.
    /// Test: `ingest_file_matches_python`.
    // #12292: W3d1, the ingest's ctx_sig.
    pub fn sig(&mut self) -> String {
        use serde_json::json;
        let dumps = |v: &Value| crate::pyjson::to_python_json(v, true).unwrap_or_default();
        let stops: Vec<Value> = self
            .stops()
            .iter()
            .map(|(k, v)| json!([k, dumps(v)]))
            .collect();
        let c = &self.ctx;
        let by_session: serde_json::Map<String, Value> = c
            .by_session
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    json!(v.iter().map(|i| c.cols[*i].id.clone()).collect::<Vec<_>>()),
                )
            })
            .collect();
        let mut inc: Vec<(String, f64, Option<f64>)> =
            c.tl.incarnations()
                .map(|i| (i.id.clone(), i.open, i.close.filter(|x| *x != 0.0)))
                .collect();
        inc.sort_by(|a, b| {
            (&a.0, a.1, a.2.unwrap_or(0.0))
                .partial_cmp(&(&b.0, b.1, b.2.unwrap_or(0.0)))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let doc = json!([
            c.index.keys().collect::<Vec<_>>(),
            by_session,
            c.goal_of
                .iter()
                .map(|(k, v)| json!([k, v]))
                .collect::<Vec<_>>(),
            c.titems.keys().collect::<Vec<_>>(),
            inc.iter()
                .map(|(id, open, close)| json!([id, open, close.map_or(json!(0), |x| json!(x))]))
                .collect::<Vec<_>>(),
            stops
        ]);
        crate::sha1::sha1_hex(dumps(&doc).as_bytes())
    }

    /// `handback(raw, stamp, ret, tuid)`: `None` when the dispatch of `raw`
    /// is verified, else its bucket ([`MISSING`], [`MISMATCH`], [`UNVERIFIED`]).
    pub fn handback(
        &mut self,
        raw: &str,
        stamp: Option<&str>,
        ret: Option<&str>,
        tuid: Option<&str>,
    ) -> Option<&'static str> {
        let ev = match tuid.filter(|t| !t.is_empty()) {
            Some(t) => self.stops().get(t).cloned(),
            None => None,
        };
        let stop = ev
            .as_ref()
            .and_then(|e| e.get("outcome"))
            .and_then(Value::as_str);
        match stop {
            Some(MISSING) => return Some(MISSING),
            Some(MISMATCH) => return Some(MISMATCH),
            Some("unbound") => return Some(UNVERIFIED),
            _ => {}
        }
        let same = |tag: &str| {
            let (rid, rstamp) = tag.split_once('@').unwrap_or((tag, ""));
            rid == raw
                && (stamp.is_none()
                    || rstamp.is_empty()
                    || Some(format!("@{rstamp}").as_str()) == stamp)
        };
        if let Some(e) = &ev {
            let bad = ["bound", "returned"]
                .iter()
                .filter_map(|k| e.get(*k).and_then(Value::as_str))
                .any(|v| !v.is_empty() && !same(v));
            if bad {
                return Some(MISMATCH);
            }
        }
        if let Some(r) = ret.filter(|r| !r.is_empty() && *r != MALFORMED) {
            return (!same(r)).then_some(MISMATCH);
        }
        (stop != Some("ok")).then_some(MISSING)
    }

    /// `resolve(project, tm, raw, origin, ts, kind, ret, tuid, stamp)`:
    /// `(task_id, column, src)`.
    pub fn resolve(&mut self, m: &Message<'_>) -> (String, Option<String>, String) {
        if m.kind == "agent" && !self.known(m.raw) {
            return (UNVERIFIED.to_owned(), None, UNVERIFIED.to_owned());
        }
        if m.kind == "agent"
            && let Some(b) = self.handback(m.raw.unwrap_or_default(), m.stamp, m.ret, m.tuid)
        {
            return (b.to_owned(), None, b.to_owned());
        }
        let (col, pm, src) = self.ctx.map_to_architect(m.project, m.tm, m.raw, m.ts);
        let src = if src == "task" {
            format!(
                "task:{}",
                m.origin.filter(|o| !o.is_empty()).unwrap_or("line")
            )
        } else {
            src.to_owned()
        };
        (pm, col, src)
    }
}

/// One message to resolve (`resolve`'s arguments).
#[derive(Debug, Clone, Copy, Default)]
pub struct Message<'a> {
    /// The Claude project directory name.
    pub project: &'a str,
    /// Its tm session (`Resolver::tm`).
    pub tm: &'a str,
    /// The task id the transcript named.
    pub raw: Option<&'a str>,
    /// `line`, `sticky` or `prompt`.
    pub origin: Option<&'a str>,
    /// Epoch seconds.
    pub ts: f64,
    /// `main` or `agent`.
    pub kind: &'a str,
    /// The task id the subagent's final message returned.
    pub ret: Option<&'a str>,
    /// The dispatch tool_use_id.
    pub tuid: Option<&'a str>,
    /// The prompt's `@MMDD` stamp, `@` included.
    pub stamp: Option<&'a str>,
}
