//! Subagent transcripts: `_scan_transcript` and `collect_agents`.
//!
//! Why: the Live view shows each PM's active subagents with their tokens,
//! context and last tool calls, read incrementally so a poll every few
//! seconds costs only the new bytes.
//! What: [`AgentCache`] is `_agent_cache`, owned by the server's
//! [`super::HarnessState`] instead of a module global: per path the read
//! offset, output tokens per request, first timestamp, last tool and file,
//! the ended flag, the last context size and the last tool events. Only
//! agentType, description, tool names, file basenames, counts and times are
//! served, never transcript content.
//! Test: `harness_build_matches_python` (src/dashboard/harness/tests.rs).

use std::collections::HashMap;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::Path;

use super::files::{agent_files, mtime, read_json, scandir};
use super::text::{chars, iso, one_line, one_line_str};
use super::{AGENT_MAX_S, AGENT_OK_S, AGENT_SLOW_S, DOC_WINDOW_S, READ_CAP, SESSION_DIRS};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, truthy};

const AGENT_EVENTS: usize = 12;
const CACHE_MAX: usize = 2000;

/// One tool event: `{epoch, tool, file}`.
#[derive(Clone, PartialEq)]
pub(crate) struct Event {
    epoch: Option<i64>,
    tool: String,
    file: String,
}

#[derive(Default)]
struct Scan {
    seq: u64,
    off: u64,
    req: HashMap<String, i64>,
    first: Option<f64>,
    tool: String,
    file: String,
    end: bool,
    ctx: Option<i64>,
    ev: Vec<Event>,
}

/// What one scan returns (Python keeps using its dict after evicting it).
struct View {
    first: Option<f64>,
    tool: String,
    file: String,
    end: bool,
    ctx: Option<i64>,
    ev: Vec<Event>,
    tokens: i64,
}

/// `_agent_cache`: per-path scan state, evicted oldest-first past 2000.
#[derive(Default)]
pub(crate) struct AgentCache {
    map: HashMap<String, Scan>,
    seq: u64,
}

/// One agent row; `sid` is popped by the build for the exact join.
pub(crate) struct Agent {
    pub(crate) sid: String,
    pub(crate) state: &'static str,
    pub(crate) tokens: i64,
    pub(crate) row: Vec<(String, PyValue)>,
}

fn int_of(v: Option<&PyValue>) -> Option<i64> {
    match v? {
        PyValue::Int(PyInt::Small(n)) => Some(*n),
        PyValue::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

fn basename_of(v: Option<&PyValue>) -> String {
    match v {
        Some(PyValue::Str(p)) => crate::lifecycle::pyos::basename(p).to_owned(),
        _ => String::new(),
    }
}

impl AgentCache {
    /// `_scan_transcript(path, now)`: `None` when the file cannot be stat'ed.
    fn scan(&mut self, path: &Path) -> Option<View> {
        let size = std::fs::metadata(path).ok()?.len();
        let key = path.to_string_lossy().into_owned();
        self.seq += 1;
        let seq = self.seq;
        let c = self.map.entry(key).or_insert_with(|| Scan {
            seq,
            ..Scan::default()
        });
        if size < c.off {
            *c = Scan {
                seq: c.seq,
                ..Scan::default()
            };
        }
        if c.off == 0 && c.first.is_none() {
            c.first = first_timestamp(path);
        }
        if size > c.off {
            let start = if size - c.off > READ_CAP {
                size - READ_CAP
            } else {
                c.off
            };
            if let Ok(data) = read_from(path, start, size)
                && let Some(cut) = data.iter().rposition(|b| *b == b'\n')
            {
                c.off = start + cut as u64 + 1;
                for ln in byte_lines(&data[..=cut]) {
                    read_row(c, ln);
                }
            }
        }
        let view = View {
            first: c.first,
            tool: c.tool.clone(),
            file: c.file.clone(),
            end: c.end,
            ctx: c.ctx,
            ev: c.ev.clone(),
            tokens: c.req.values().sum(),
        };
        if self.map.len() > CACHE_MAX {
            let mut keys: Vec<(u64, String)> =
                self.map.iter().map(|(k, v)| (v.seq, k.clone())).collect();
            keys.sort();
            for (_, k) in keys.into_iter().take(CACHE_MAX / 2) {
                self.map.remove(&k);
            }
        }
        Some(view)
    }
}

/// The first line's `timestamp` (`readline(65536)`).
fn first_timestamp(path: &Path) -> Option<f64> {
    let f = std::fs::File::open(path).ok()?;
    let mut head = Vec::new();
    std::io::BufReader::new(f.take(65536))
        .read_until(b'\n', &mut head)
        .ok()?;
    let v = crate::pyjson_load::loads(std::str::from_utf8(&head).ok()?).ok()?;
    iso(get(&v, "timestamp"))
}

/// The bytes `start..size` of a file.
pub(crate) fn read_from(path: &Path, start: u64, size: u64) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut data = Vec::new();
    f.take(size - start).read_to_end(&mut data)?;
    Ok(data)
}

/// `bytes.splitlines()`: `\n`, `\r` and `\r\n`.
pub(crate) fn byte_lines(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let (mut i, mut start) = (0, 0);
    while i < data.len() {
        match data[i] {
            b'\n' => {
                out.push(&data[start..i]);
                start = i + 1;
            }
            b'\r' => {
                out.push(&data[start..i]);
                if data.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < data.len() {
        out.push(&data[start..]);
    }
    out
}

/// One transcript line folded into the scan.
fn read_row(c: &mut Scan, ln: &[u8]) {
    let Some(r) = std::str::from_utf8(ln)
        .ok()
        .and_then(|t| crate::pyjson_load::loads(t).ok())
    else {
        return;
    };
    let Some(m @ PyValue::Dict(_)) = get(&r, "message") else {
        return;
    };
    if !matches!(get(&r, "type"), Some(PyValue::Str(t)) if t == "assistant") {
        return;
    }
    if let Some(u @ PyValue::Dict(_)) = get(m, "usage")
        && let Some(out) = int_of(get(u, "output_tokens"))
    {
        let id = get(&r, "requestId")
            .filter(|v| truthy(v))
            .or_else(|| get(&r, "uuid"));
        c.req
            .insert(id.map_or("None".into(), crate::pyval::repr), out);
        let ctx: i64 = [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .filter_map(|k| int_of(get(u, k)))
        .sum();
        if ctx != 0 {
            c.ctx = Some(ctx);
        }
    }
    c.end = matches!(get(m, "stop_reason"), Some(PyValue::Str(t)) if t == "end_turn");
    let Some(PyValue::List(content)) = get(m, "content") else {
        return;
    };
    for blk in content {
        if !matches!(get(blk, "type"), Some(PyValue::Str(t)) if t == "tool_use") {
            continue;
        }
        c.tool = super::text::str_or_empty(get(blk, "name"));
        let inp = get(blk, "input").filter(|v| matches!(v, PyValue::Dict(_)));
        let fp = inp.and_then(|i| {
            get(i, "file_path")
                .filter(|v| truthy(v))
                .or_else(|| get(i, "path").filter(|v| truthy(v)))
        });
        c.file = basename_of(fp);
        let t = iso(get(&r, "timestamp"));
        let ev = Event {
            epoch: t.filter(|t| *t != 0.0).map(|t| t as i64),
            tool: chars(&c.tool, 40),
            file: one_line_str(&c.file, 60),
        };
        let same =
            c.ev.last()
                .is_some_and(|l| l.tool == ev.tool && l.file == ev.file);
        if !same {
            c.ev.push(ev);
            if c.ev.len() > AGENT_EVENTS {
                c.ev.remove(0);
            }
        }
    }
}

/// `max(dir mtime, <dir>.jsonl mtime)`, 0 on a stat error.
fn stamp(p: &Path) -> f64 {
    let Some(d) = mtime(p) else { return 0.0 };
    let j = std::path::PathBuf::from(format!("{}.jsonl", p.display()));
    if !j.exists() {
        return d.max(0.0);
    }
    mtime(&j).map_or(0.0, |m| d.max(m))
}

fn ev_value(e: &Event) -> PyValue {
    PyValue::Dict(vec![
        (
            "epoch".into(),
            e.epoch
                .map_or(PyValue::Null, |n| PyValue::Int(PyInt::Small(n))),
        ),
        ("tool".into(), s(&e.tool)),
        ("file".into(), s(&e.file)),
    ])
}

/// `collect_agents(projects_dir, dirs, now)`: `{dir: [agent]}` for the
/// subagents of the newest session dirs, live and recently ended.
pub(crate) fn collect_agents(
    cache: &mut AgentCache,
    projects_dir: &Path,
    dirs: &[String],
    now: f64,
) -> Vec<(String, Vec<Agent>)> {
    let mut out: Vec<(String, Vec<Agent>)> = Vec::new();
    for d in dirs {
        let Some(ents) = scandir(&projects_dir.join(d)) else {
            continue;
        };
        let mut ents: Vec<_> = ents
            .into_iter()
            .filter(|(_, p)| p.is_dir())
            .map(|(n, p)| (stamp(&p), n, p))
            .collect();
        ents.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (st, sid, p) in ents.into_iter().take(SESSION_DIRS) {
            if now - st > DOC_WINDOW_S {
                break;
            }
            for jp in agent_files(&p) {
                let Some(m) = mtime(&jp) else { continue };
                let age = now - m;
                if age > AGENT_MAX_S {
                    continue;
                }
                if let Some(a) = agent(cache, &jp, &sid, age, now) {
                    match out.iter_mut().find(|(k, _)| k == d) {
                        Some(slot) => slot.1.push(a),
                        None => out.push((d.clone(), vec![a])),
                    }
                }
            }
        }
    }
    out
}

/// One agent row from its transcript and meta file.
fn agent(cache: &mut AgentCache, jp: &Path, sid: &str, age: f64, now: f64) -> Option<Agent> {
    let js = jp.to_string_lossy();
    let mp = std::path::PathBuf::from(format!("{}.meta.json", &js[..js.len() - 6]));
    let meta = read_json(&mp).unwrap_or(PyValue::Dict(Vec::new()));
    let c = cache.scan(jp)?;
    let name = jp.file_name()?.to_string_lossy().into_owned();
    let aid = &name["agent-".len()..name.len() - ".jsonl".len()];
    let first = c.first.filter(|f| *f != 0.0).unwrap_or_else(|| {
        if mp.exists() {
            ctime(&mp).unwrap_or(now - age)
        } else {
            now - age
        }
    });
    let done = get(&meta, "finished").is_some_and(truthy) || c.end;
    let state = if done {
        "done"
    } else if age <= AGENT_OK_S {
        "ok"
    } else if age <= AGENT_SLOW_S {
        "slow"
    } else {
        "park"
    };
    let base = if done { now - age } else { now };
    let tokens = c.tokens;
    let int = |n: i64| PyValue::Int(PyInt::Small(n));
    let agent_type = get(&meta, "agentType").filter(|v| truthy(v));
    let row = vec![
        ("id".into(), s(&chars(aid, 8))),
        (
            "type".into(),
            s(&agent_type.map_or("agent".into(), crate::pyval::py_str)),
        ),
        ("task".into(), s(&one_line(get(&meta, "description"), 100))),
        ("state".into(), s(state)),
        ("elapsed_s".into(), int(((base - first) as i64).max(0))),
        ("tokens".into(), int(tokens)),
        (
            "ctx_k".into(),
            c.ctx.map_or(PyValue::Null, |x| {
                PyValue::Float(super::text::round1(x as f64 / 1000.0))
            }),
        ),
        (
            "events".into(),
            PyValue::List(c.ev.iter().map(ev_value).collect()),
        ),
        (
            "act".into(),
            s(&one_line_str(
                crate::pystr::strip(&format!("{} {}", c.tool, c.file)),
                60,
            )),
        ),
        (
            "worktree".into(),
            PyValue::Bool(get(&meta, "spawnedWithWorktree").is_some_and(truthy)),
        ),
        (
            "branch".into(),
            s(&one_line(get(&meta, "worktreeBranch"), 60)),
        ),
    ];
    Some(Agent {
        sid: sid.to_owned(),
        state,
        tokens,
        row,
    })
}

/// `os.stat(p).st_ctime`.
fn ctime(p: &Path) -> Option<f64> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).ok()?;
    Some(m.ctime() as f64 + m.ctime_nsec() as f64 / 1e9)
}
