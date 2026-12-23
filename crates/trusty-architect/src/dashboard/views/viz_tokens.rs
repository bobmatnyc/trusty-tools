//! `dashboard_viz.read_token_state` and `tokens_from_state`: the
//! incremental scan of `token-hourly.jsonl` behind the Visualize view.
//!
//! Why: the hourly token file grows all day; the view re-reads only the
//! bytes appended since its last cursor, so a refresh stays cheap.
//! What: [`TokenState`] is the cursor (`offset`, the `head` and `tail`
//! sha1 checks, and the per `hour|dir` cells `[turns, ctx, out]` in
//! insertion order); [`read_token_state`] reads from the cursor when the
//! bytes before it are unchanged, else rescans; [`tokens_from_state`]
//! aggregates the cells for the payload.
//! Test: `viz_token_state_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 2.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use super::{ViewsError, dict, dumps, int, text};
use crate::inbox::cursor::py_int;
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::{get, truthy, type_name};

/// The digest window, bytes.
const BLOCK: u64 = 4096;

/// The token-file cursor: `{"offset", "head", "tail", "cells"}`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenState {
    /// Bytes consumed (whole lines only).
    pub offset: u64,
    /// sha1 of the first `min(4096, offset)` bytes.
    pub head: String,
    /// sha1 of the 4096 bytes that end at `offset`.
    pub tail: String,
    /// `{"hour|dir": [turns, ctx, out]}`, in insertion order.
    pub cells: Vec<(String, [i64; 3])>,
}

impl TokenState {
    /// `json.dumps(state)`: the cursor the cache stores.
    pub fn to_json(&self) -> String {
        dumps(&self.to_py())
    }

    pub(crate) fn to_py(&self) -> PyValue {
        let cells = self
            .cells
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    PyValue::List(v.iter().map(|n| int(*n)).collect()),
                )
            })
            .collect();
        dict(vec![
            (
                "offset",
                int(i64::try_from(self.offset).unwrap_or(i64::MAX)),
            ),
            ("head", text(self.head.clone())),
            ("tail", text(self.tail.clone())),
            ("cells", PyValue::Dict(cells)),
        ])
    }

    /// The cursor back from its JSON text; `None` for any other shape.
    /// Departure: Python reads a malformed stored cursor partly and may
    /// raise; here it is ignored and the file is rescanned.
    pub fn from_json(text: &str) -> Option<Self> {
        let v = loads(text).ok()?;
        let s = |k: &str| match get(&v, k) {
            Some(PyValue::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let offset = match get(&v, "offset")? {
            PyValue::Int(PyInt::Small(n)) => u64::try_from(*n).ok()?,
            _ => return None,
        };
        let PyValue::Dict(raw) = get(&v, "cells")? else {
            return None;
        };
        let mut cells = Vec::with_capacity(raw.len());
        for (k, c) in raw {
            let PyValue::List(l) = c else { return None };
            let n: Vec<i64> = l
                .iter()
                .map(|x| match x {
                    PyValue::Int(PyInt::Small(n)) => Some(*n),
                    _ => None,
                })
                .collect::<Option<_>>()?;
            cells.push((k.clone(), <[i64; 3]>::try_from(n).ok()?));
        }
        Some(Self {
            offset,
            head: s("head")?,
            tail: s("tail")?,
            cells,
        })
    }
}

fn os_err(e: &std::io::Error, path: &str) -> ViewsError {
    ViewsError::new(
        crate::writers::os_class(e),
        crate::writers::errno_text(e, path),
    )
}

/// `_digest(f, end, head)`.
fn digest(f: &mut std::fs::File, end: u64, head: bool) -> std::io::Result<String> {
    f.seek(SeekFrom::Start(if head {
        0
    } else {
        end.saturating_sub(BLOCK)
    }))?;
    let mut buf = Vec::new();
    f.take(end.min(BLOCK)).read_to_end(&mut buf)?;
    Ok(crate::sha1::sha1_hex(&buf))
}

/// `WORKTREE.sub("", project)` (`--claude-worktrees-.*$`).
fn fold_worktree(p: &str) -> String {
    const MARK: &str = "--claude-worktrees-";
    let mut from = 0;
    while let Some(i) = p[from..].find(MARK).map(|i| i + from) {
        let rest = &p[i..];
        match rest.find('\n') {
            None => return p[..i].to_owned(),
            Some(n) if n + 1 == rest.len() => return format!("{}\n", &p[..i]),
            Some(_) => from = i + 1,
        }
    }
    p.to_owned()
}

/// The `OverflowError` for a count past `i64`. Departure: Python's ints
/// are unbounded; the port refuses the scan instead of wrapping.
fn overflow() -> ViewsError {
    ViewsError::new("OverflowError", "token count past the 64-bit range")
}

/// `int(v or 0)`: `Ok(None)` where Python raises `ValueError`/`TypeError`
/// (the line is skipped).
///
/// # Errors
/// An infinite float (Python's uncaught `OverflowError`) or an int past `i64`.
fn int_or_zero(v: Option<&PyValue>) -> Result<Option<i64>, ViewsError> {
    match v.filter(|x| truthy(x)) {
        None => Ok(Some(0)),
        Some(PyValue::Float(f)) if f.is_infinite() => Err(ViewsError::new(
            "OverflowError",
            "cannot convert float infinity to integer",
        )),
        Some(PyValue::Int(PyInt::Big(_))) => Err(overflow()),
        Some(x) => Ok(py_int(x)),
    }
}

/// `hour + "|" + d` with a non-`str` hour: the `TypeError` Python raises.
fn concat_error(hour: &PyValue) -> ViewsError {
    let msg = match hour {
        PyValue::List(_) => "can only concatenate list (not \"str\") to list".to_owned(),
        other => format!(
            "unsupported operand type(s) for +: '{}' and 'str'",
            type_name(other)
        ),
    };
    ViewsError::new("TypeError", msg)
}

/// Why: `read_token_state(token_file, prev)`, the cursor scan.
/// What: an unopenable file is the empty state; with `prev` whose offset
/// fits and whose head and tail digests still match, only the bytes after
/// it are read; a half-written last line waits for the next call. A line
/// that is not JSON, lacks `hour`/`project`, or has a count `int()`
/// refuses is skipped, as in Python.
/// Test: `viz_token_state_matches_python_goldens`.
///
/// # Errors
/// A read that fails after the open, or a line whose `hour` is not a
/// string (Python's uncaught `TypeError`).
pub fn read_token_state(path: &Path, prev: Option<&TokenState>) -> Result<TokenState, ViewsError> {
    let ps = path.to_string_lossy();
    let Ok(mut f) = std::fs::File::open(path) else {
        return Ok(TokenState::default());
    };
    let size = f.metadata().map_err(|e| os_err(&e, &ps))?.len();
    let (mut off, mut cells) = (0, Vec::new());
    if let Some(p) = prev
        && 0 < p.offset
        && p.offset <= size
        && digest(&mut f, p.offset, true).map_err(|e| os_err(&e, &ps))? == p.head
        && digest(&mut f, p.offset, false).map_err(|e| os_err(&e, &ps))? == p.tail
    {
        off = p.offset;
        cells.clone_from(&p.cells);
    }
    let mut index: HashMap<String, usize> = cells
        .iter()
        .enumerate()
        .map(|(i, (k, _))| (k.clone(), i))
        .collect();
    f.seek(SeekFrom::Start(off)).map_err(|e| os_err(&e, &ps))?;
    let mut data = Vec::new();
    (&mut f)
        .take(size - off)
        .read_to_end(&mut data)
        .map_err(|e| os_err(&e, &ps))?;
    let end = data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let text = String::from_utf8_lossy(&data[..end]);
    for line in crate::pystr::splitlines(&text) {
        let Ok(r) = loads(line) else { continue };
        if !matches!(r, PyValue::Dict(_)) {
            continue;
        }
        let (Some(hour), Some(PyValue::Str(project))) = (get(&r, "hour"), get(&r, "project"))
        else {
            continue;
        };
        let Some(n) = int_or_zero(get(&r, "out_tokens"))? else {
            continue;
        };
        let Some(turns) = int_or_zero(get(&r, "turns"))? else {
            continue;
        };
        let Some(p50) = int_or_zero(get(&r, "ctx_p50"))? else {
            continue;
        };
        let PyValue::Str(hour) = hour else {
            return Err(concat_error(hour));
        };
        let key = format!("{hour}|{}", fold_worktree(project));
        let i = *index.entry(key.clone()).or_insert_with(|| {
            cells.push((key, [0, 0, 0]));
            cells.len() - 1
        });
        let e = &mut cells[i].1;
        let ctx = turns.checked_mul(p50).ok_or_else(overflow)?;
        e[0] = e[0].checked_add(turns).ok_or_else(overflow)?;
        e[1] = e[1].checked_add(ctx).ok_or_else(overflow)?;
        e[2] = e[2].checked_add(n).ok_or_else(overflow)?;
    }
    off += end as u64;
    Ok(TokenState {
        offset: off,
        head: digest(&mut f, off, true).map_err(|e| os_err(&e, &ps))?,
        tail: digest(&mut f, off, false).map_err(|e| os_err(&e, &ps))?,
        cells,
    })
}

/// `_dirs(state)`: the distinct directory names, in first-seen order.
pub(crate) fn dirs(state: &TokenState) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    state
        .cells
        .iter()
        .filter_map(|(k, _)| k.split_once('|').map(|(_, d)| d.to_owned()))
        .filter(|d| seen.insert(d.clone()))
        .collect()
}

/// `tokens_from_state(...)`'s answer: rows, per-dir totals, ctx hours.
pub(crate) struct Aggregate {
    pub(crate) rows: PyValue,
    pub(crate) totals: BTreeMap<String, i64>,
    pub(crate) ctx_hours: PyValue,
}

/// `tokens_from_state(state, attr, since_hour)`; `goal_of(dir)` is
/// `attr.get(d, {}).get("goal", "")`.
///
/// # Errors
/// A sum past `i64` (see [`overflow`]).
pub(crate) fn tokens_from_state(
    state: &TokenState,
    goal_of: &dyn Fn(&str) -> String,
    since_hour: &str,
) -> Result<Aggregate, ViewsError> {
    let mut agg: BTreeMap<(String, String), i64> = BTreeMap::new();
    let mut totals: BTreeMap<String, i64> = BTreeMap::new();
    let mut ctx: BTreeMap<(String, String), [i64; 3]> = BTreeMap::new();
    for (k, cell) in &state.cells {
        let Some((hour, d)) = k.split_once('|') else {
            continue;
        };
        if hour < since_hour {
            continue;
        }
        let a = agg.entry((hour.to_owned(), goal_of(d))).or_insert(0);
        *a = a.checked_add(cell[2]).ok_or_else(overflow)?;
        let t = totals.entry(d.to_owned()).or_insert(0);
        *t = t.checked_add(cell[2]).ok_or_else(overflow)?;
        ctx.insert((hour.to_owned(), d.to_owned()), *cell);
    }
    let rows = agg
        .into_iter()
        .map(|((h, g), n)| dict(vec![("hour", text(h)), ("goal", text(g)), ("out", int(n))]))
        .collect();
    let ctx_hours = ctx
        .into_iter()
        .filter(|(_, e)| e[1] != 0 || e[2] != 0)
        .map(|((h, d), e)| {
            dict(vec![
                ("hour", text(h)),
                ("dir", text(d)),
                ("turns", int(e[0])),
                ("ctx", int(e[1])),
                ("out", int(e[2])),
            ])
        })
        .collect();
    Ok(Aggregate {
        rows: PyValue::List(rows),
        totals,
        ctx_hours: PyValue::List(ctx_hours),
    })
}
