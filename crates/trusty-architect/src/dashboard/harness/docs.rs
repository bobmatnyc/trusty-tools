//! The Docs tab: `_scan_docs`, `collect_docs`, `doc_title`, `file_loc`,
//! `doc_id` and `doc_diff`.
//!
//! Why: the Live page lists files the fleet wrote or edited in the last
//! `DOC_WINDOW_S`, with the diff of each latest change, read incrementally
//! from the joined transcripts.
//! What: [`DocState`] is `_doc_state` plus `_title_cache` and `_loc_cache`
//! ([`super::meta::FileMeta`]),
//! owned by [`super::HarnessState`] behind one lock (`_doc_lock`). A scan
//! appends Write/Edit/MultiEdit changes (secret-named paths skipped, hunks
//! scrubbed) and, for the Architect's own transcripts, SendMessage sends.
//! Test: `harness_build_matches_python`, `harness_text_matches_python`
//! (src/dashboard/harness/tests.rs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::agents::{byte_lines, read_from};
use super::files::{mtime, scandir};
use super::text::{TEXT_MAX, chars, doc_denied, iso, one_line, scrub};
use super::{DOC_WINDOW_S, READ_CAP, WINDOW_S};
use crate::lifecycle::pyos::{basename, dirname};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, truthy};

const DOC_FILES: usize = 10;
const DOC_KEEP: usize = 800;
const DOC_ROWS: usize = 300;
const OFF_MAX: usize = 2000;

/// One recorded change.
#[derive(Clone)]
pub(crate) struct Change {
    path: String,
    session: String,
    agent: String,
    doc: bool,
    tool: String,
    epoch: i64,
    ts: String,
    hunks: Vec<(String, String)>,
    new_file: bool,
}

/// One SendMessage send: `{ts, epoch, dir: "out", session, kind, text}`.
#[derive(Clone)]
pub(crate) struct Send {
    pub(crate) ts: String,
    pub(crate) epoch: i64,
    pub(crate) session: String,
    pub(crate) text: String,
}

/// `_doc_state`, `_title_cache` and `_loc_cache`.
#[derive(Default)]
pub(crate) struct DocState {
    off: HashMap<String, (u64, u64)>,
    seq: u64,
    changes: Vec<Change>,
    sends: Vec<Send>,
    pub(crate) meta: super::meta::FileMeta,
}

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

fn int(n: i64) -> PyValue {
    PyValue::Int(PyInt::Small(n))
}

/// `doc_id(path, epoch)`: 12 hex characters of `sha1("path|epoch")`.
pub(crate) fn doc_id(path: &str, epoch: i64) -> String {
    let h = crate::sha1::sha1_hex(format!("{path}|{epoch}").as_bytes());
    h[..12].to_owned()
}

impl DocState {
    fn set_off(&mut self, path: &str, off: u64) {
        self.seq += 1;
        let seq = self.seq;
        self.off
            .entry(path.to_owned())
            .and_modify(|e| e.1 = off)
            .or_insert((seq, off));
    }

    /// `_scan_docs(path, owner, scan_sends)`.
    fn scan(&mut self, path: &Path, owner: &str, scan_sends: bool) {
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        let size = meta.len();
        let key = path.to_string_lossy().into_owned();
        let mut off = self.off.get(&key).map_or(0, |e| e.1);
        if size < off {
            off = 0;
        }
        if size <= off {
            return;
        }
        let start = off.max(size.saturating_sub(READ_CAP));
        let Ok(data) = read_from(path, start, size) else {
            return;
        };
        let Some(cut) = data.iter().rposition(|b| *b == b'\n') else {
            return;
        };
        self.set_off(&key, start + cut as u64 + 1);
        let base = basename(&key);
        let agent = match base.strip_prefix("agent-") {
            Some(r) => chars(r.strip_suffix(".jsonl").unwrap_or(r), 8),
            None => String::new(),
        };
        for ln in byte_lines(&data[..=cut]) {
            if !ln.windows(10).any(|w| w == b"\"tool_use\"") {
                continue;
            }
            if let Some(r) = std::str::from_utf8(ln)
                .ok()
                .and_then(|t| crate::pyjson_load::loads(t).ok())
            {
                self.row(&r, owner, &agent, scan_sends);
            }
        }
        if self.changes.len() > DOC_KEEP {
            self.changes.drain(..self.changes.len() - DOC_KEEP);
        }
        if self.sends.len() > DOC_KEEP {
            self.sends.drain(..self.sends.len() - DOC_KEEP);
        }
        if self.off.len() > OFF_MAX {
            let mut keys: Vec<(u64, String)> =
                self.off.iter().map(|(k, v)| (v.0, k.clone())).collect();
            keys.sort();
            for (_, k) in keys.into_iter().take(OFF_MAX / 2) {
                self.off.remove(&k);
            }
        }
    }

    /// One transcript row's tool calls.
    fn row(&mut self, r: &PyValue, owner: &str, agent: &str, scan_sends: bool) {
        let (Some(m @ PyValue::Dict(_)), Some(t)) = (get(r, "message"), iso(get(r, "timestamp")))
        else {
            return;
        };
        let Some(PyValue::List(content)) = get(m, "content") else {
            return;
        };
        let Some(PyValue::Str(ts)) = get(r, "timestamp") else {
            return;
        };
        let ts = format!("{}Z", chars(ts, 19));
        for blk in content {
            if !matches!(get(blk, "type"), Some(PyValue::Str(x)) if x == "tool_use") {
                continue;
            }
            let name = match get(blk, "name") {
                Some(PyValue::Str(n)) => n.as_str(),
                _ => "",
            };
            let inp = match get(blk, "input") {
                Some(i @ PyValue::Dict(_)) => i,
                Some(v) if truthy(v) => continue,
                _ => &PyValue::Dict(Vec::new()),
            };
            let fp = match get(inp, "file_path") {
                Some(PyValue::Str(f)) => Some(f.as_str()),
                _ => None,
            };
            if let Some(fp) = fp.filter(|f| {
                matches!(name, "Write" | "Edit" | "MultiEdit")
                    && f.starts_with('/')
                    && !doc_denied(f)
            }) {
                let hunks: Vec<(Option<&PyValue>, Option<&PyValue>)> = match name {
                    "Write" => vec![(None, get(inp, "content"))],
                    "Edit" => vec![(get(inp, "old_string"), get(inp, "new_string"))],
                    _ => match get(inp, "edits") {
                        Some(PyValue::List(es)) => es
                            .iter()
                            .filter(|e| matches!(e, PyValue::Dict(_)))
                            .map(|e| (get(e, "old_string"), get(e, "new_string")))
                            .collect(),
                        _ => Vec::new(),
                    },
                };
                self.changes.push(Change {
                    path: fp.to_owned(),
                    session: owner.to_owned(),
                    agent: agent.to_owned(),
                    doc: fp.ends_with(".md"),
                    tool: name.to_owned(),
                    epoch: t as i64,
                    ts: ts.clone(),
                    hunks: hunks
                        .into_iter()
                        .map(|(a, b)| (scrub(a), scrub(b)))
                        .take(20)
                        .collect(),
                    new_file: name == "Write",
                });
            } else if scan_sends
                && name == "SendMessage"
                && let Some(PyValue::Str(to)) = get(inp, "to")
            {
                let msg = get(inp, "message")
                    .filter(|v| truthy(v))
                    .or_else(|| get(inp, "summary"));
                self.sends.push(Send {
                    ts: ts.clone(),
                    epoch: t as i64,
                    session: to.clone(),
                    text: one_line(msg, TEXT_MAX),
                });
            }
        }
    }

    /// `doc_diff(id)`: the unified diff of the latest change behind a row id.
    pub(crate) fn diff(&self, id: &str) -> Option<PyValue> {
        let c = self
            .changes
            .iter()
            .rev()
            .find(|c| doc_id(&c.path, c.epoch) == id)?;
        let mut out = Vec::new();
        for (a, b) in &c.hunks {
            let (la, lb) = (crate::pystr::splitlines(a), crate::pystr::splitlines(b));
            out.extend(super::difflib::unified_diff(&la, &lb, 2));
        }
        Some(PyValue::Dict(vec![
            ("id".into(), s(id)),
            ("path".into(), s(&c.path)),
            ("tool".into(), s(&c.tool)),
            ("ts".into(), s(&c.ts)),
            ("new_file".into(), PyValue::Bool(c.new_file)),
            ("diff".into(), s(&out.join("\n"))),
        ]))
    }
}

/// The scan inputs of [`collect_docs`].
pub(crate) struct DocScan<'a> {
    /// `{encoded dir: session}`, in order.
    pub(crate) dir_owner: &'a [(String, String)],
    /// `{project: root}`, in order.
    pub(crate) roots: &'a [(String, String)],
    /// The Architect's transcript dir: its sends are collected too.
    pub(crate) architect_dir: Option<&'a str>,
    /// The session names a send's `to` resolves against.
    pub(crate) names: &'a [String],
}

/// The transcripts of one dir to scan: main ones and subagents', newest
/// first, `DOC_FILES` each.
fn dir_files(base: &Path, now: f64, failed: &mut usize) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    let ents = scandir(base)?;
    let mut stamps: HashMap<String, f64> = HashMap::new();
    let mut mains: Vec<(f64, PathBuf)> = Vec::new();
    for (n, p) in &ents {
        if p.is_file() && n.ends_with(".jsonl") {
            let Some(m) = mtime(p) else {
                *failed += 1;
                continue;
            };
            stamps.insert(n[..n.len() - 6].to_owned(), m);
            if now - m <= DOC_WINDOW_S {
                mains.push((m, p.clone()));
            }
        }
    }
    mains.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut subs: Vec<(f64, PathBuf)> = Vec::new();
    for (n, p) in &ents {
        if !p.is_dir() {
            continue;
        }
        let Some(dm) = mtime(p) else {
            *failed += 1;
            continue;
        };
        if now - dm.max(stamps.get(n).copied().unwrap_or(0.0)) > DOC_WINDOW_S {
            continue;
        }
        let sub = p.join("subagents");
        let Ok(rd) = std::fs::read_dir(&sub) else {
            if sub.exists() {
                *failed += 1;
            }
            continue;
        };
        for a in rd.filter_map(Result::ok) {
            let an = a.file_name().to_string_lossy().into_owned();
            if an.starts_with("agent-") && an.ends_with(".jsonl") {
                match mtime(&a.path()) {
                    Some(m) if now - m <= DOC_WINDOW_S => subs.push((m, a.path())),
                    Some(_) => {}
                    None => {
                        *failed += 1;
                        break;
                    }
                }
            }
        }
    }
    subs.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    Some((
        mains.into_iter().take(DOC_FILES).map(|m| m.1).collect(),
        subs.into_iter().take(DOC_FILES).map(|m| m.1).collect(),
    ))
}

impl DocState {
    /// `collect_docs(...)`: `(rows, sends)`; the sends in the window get
    /// their `to` resolved in place, as the build does to Python's dicts.
    pub(crate) fn collect(
        &mut self,
        projects_dir: &Path,
        scan: &DocScan<'_>,
        now: f64,
    ) -> (Vec<PyValue>, Vec<Send>) {
        let mut failed = 0;
        for (d, owner) in scan.dir_owner {
            let Some((mains, subs)) = dir_files(&projects_dir.join(d), now, &mut failed) else {
                continue;
            };
            for p in mains {
                self.scan(&p, owner, scan.architect_dir == Some(d.as_str()));
            }
            for p in subs {
                self.scan(&p, owner, false);
            }
        }
        if failed > 0 {
            tracing::warn!("harness docs: {failed} transcript entries skipped on a stat error");
        }
        let rows = self.rows(scan.roots, now);
        let mut sends = Vec::new();
        for sd in &mut self.sends {
            if now - sd.epoch as f64 <= WINDOW_S {
                sd.session = super::status::resolve_target(&sd.session, scan.names);
                sends.push(sd.clone());
            }
        }
        (rows, sends)
    }

    fn rows(&mut self, roots: &[(String, String)], now: f64) -> Vec<PyValue> {
        let mut real: Vec<(String, String)> = roots
            .iter()
            .map(|(k, v)| (k.clone(), crate::lifecycle::pyos::realpath(v)))
            .collect();
        real.sort_by_key(|(_, r)| std::cmp::Reverse(r.chars().count()));
        let mut best: Vec<((String, String, String), Change, i64)> = Vec::new();
        for c in &self.changes {
            if now - c.epoch as f64 > DOC_WINDOW_S {
                continue;
            }
            let k = (c.path.clone(), c.session.clone(), c.agent.clone());
            match best.iter_mut().find(|b| b.0 == k) {
                Some(b) => {
                    b.2 += 1;
                    if c.epoch >= b.1.epoch {
                        b.1 = c.clone();
                    }
                }
                None => best.push((k, c.clone(), 1)),
            }
        }
        let mut rows: Vec<(i64, PyValue)> = Vec::new();
        for ((path, _, _), c, n) in best {
            let dn = dirname(&path);
            let pb = basename(&dn);
            let mut project = if pb.is_empty() {
                "?".to_owned()
            } else {
                pb.to_owned()
            };
            let mut rel = basename(&path).to_owned();
            let (mut view, mut under) = (PyValue::Null, false);
            for (rk, rr) in &real {
                if let Some(r) = path.strip_prefix(&format!("{rr}/")) {
                    (project, rel, under) = (rk.clone(), r.to_owned(), true);
                    let hidden = rel
                        .split('/')
                        .any(|x| x.starts_with('.') || x == "node_modules" || x == "target");
                    if c.doc && !hidden {
                        view =
                            PyValue::Dict(vec![("project".into(), s(rk)), ("rel".into(), s(&rel))]);
                    }
                    break;
                }
            }
            let title = if c.doc {
                self.meta.title(&path)
            } else {
                basename(&path).to_owned()
            };
            let loc = self.meta.loc(&path).map_or(PyValue::Null, int);
            rows.push((
                c.epoch,
                PyValue::Dict(vec![
                    ("id".into(), s(&doc_id(&path, c.epoch))),
                    ("title".into(), s(&title)),
                    ("full".into(), s(&path)),
                    ("path".into(), s(if under { &rel } else { &path })),
                    ("project".into(), s(&project)),
                    ("rel".into(), s(&rel)),
                    ("view".into(), view),
                    ("kind".into(), s(if c.doc { "doc" } else { "code" })),
                    ("loc".into(), loc),
                    ("session".into(), s(&c.session)),
                    ("agent".into(), s(&c.agent)),
                    ("tool".into(), s(&c.tool)),
                    ("ts".into(), s(&c.ts)),
                    ("epoch".into(), int(c.epoch)),
                    ("n".into(), int(n)),
                ]),
            ));
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.0));
        rows.into_iter().take(DOC_ROWS).map(|r| r.1).collect()
    }
}

/// A send as the message dict the build merges.
pub(crate) fn send_value(sd: &Send) -> PyValue {
    PyValue::Dict(vec![
        ("ts".into(), s(&sd.ts)),
        ("epoch".into(), int(sd.epoch)),
        ("dir".into(), s("out")),
        ("session".into(), s(&sd.session)),
        ("kind".into(), s("sendmessage")),
        ("text".into(), s(&sd.text)),
    ])
}
