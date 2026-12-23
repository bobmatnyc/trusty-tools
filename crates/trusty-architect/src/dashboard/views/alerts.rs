//! `dashboard_alerts.py`: the body of `GET /api/alerts` (#12299).
//!
//! Why: the alert pane and its icon count read one answer: the reminders on
//! the Architect's Intent Ledger and the messages in
//! `inbox/mcp-messages.jsonl`.
//! What: [`build`] answers `{reminders, messages, counts, errors}`. Reminders
//! are newest first with state `open` (fired, or past due and not acked),
//! `acked` (the last 20 done) or `upcoming`; messages are the last 50,
//! newest first, `read` when their `ts` is at or before `since`. A ledger or
//! message file that cannot be read is named in `errors` and its list stays
//! empty. Nothing is written; acking is `POST /api/remind`.
//! Test: `alerts_matches_python_goldens` (`tests/views_parity.rs`).

use std::cell::RefCell;
use std::cmp::Ordering;
use std::io::{Read, Seek, SeekFrom};

use super::{ViewsError, cut, dict, dumps, int, load_json, py_cmp, text, truthy_or};
use crate::lifecycle::pyos::join;
use crate::pyjson_load::PyValue;
use crate::pyval::{get, py_str, truthy, type_name};

const MESSAGES_MAX: usize = 50;
const ACKED_MAX: usize = 20;
const TEXT_MAX: usize = 400;
const TAIL_BYTES: u64 = 262_144;
const FMT: &str = "%Y-%m-%dT%H:%MZ";

/// A failure inside one `try` of `build`: caught (named in `errors`) or not.
enum Fail {
    Caught(String, String),
    Raised(ViewsError),
}

fn caught(class: &str, msg: impl Into<String>) -> Fail {
    Fail::Caught(class.to_owned(), msg.into())
}

fn raised(class: &str, msg: impl Into<String>) -> Fail {
    Fail::Raised(ViewsError::new(class, msg))
}

/// `(q.get("since") or [""])[0][:40]`: the `since` query value.
pub fn since_of(values: Option<&[String]>) -> String {
    values
        .and_then(|v| v.first())
        .map(|s| cut(s, 40))
        .unwrap_or_default()
}

/// `datg.load_state`: the parsed ledger, or `DatgError` with its message.
fn load_state(path: &str) -> Result<PyValue, Fail> {
    let datg = |m: String| caught("DatgError", m);
    let st = match load_json(path) {
        Ok(st) => st,
        Err(f) if f.class == "FileNotFoundError" => {
            return Err(datg("state.json missing; run init".into()));
        }
        Err(f) => {
            return Err(datg(format!(
                "state.json malformed ({}); refusing to write",
                f.message
            )));
        }
    };
    let code = get(&st, "code").map(py_str).unwrap_or_default();
    let ok = matches!(st, PyValue::Dict(_))
        && crate::il::ids::is_code(&code)
        && get(&st, "v").is_some_and(super::is_int_like)
        && matches!(get(&st, "next"), Some(PyValue::Dict(_)))
        && ["goals", "items", "tasks"]
            .iter()
            .all(|k| matches!(get(&st, k), Some(PyValue::List(_))))
        && matches!(get(&st, "session"), None | Some(PyValue::Dict(_)));
    if !ok {
        return Err(datg(
            "state.json malformed (bad shape); refusing to write".into(),
        ));
    }
    Ok(st)
}

/// `d[key]` with Python's `KeyError` (or `TypeError` for a non-dict).
fn item<'a>(d: &'a PyValue, key: &str) -> Result<&'a PyValue, Fail> {
    match d {
        PyValue::Dict(_) => {
            get(d, key).ok_or_else(|| caught("KeyError", crate::pystr::py_repr(key)))
        }
        PyValue::List(_) => Err(raised(
            "TypeError",
            "list indices must be integers or slices, not str",
        )),
        PyValue::Str(_) => Err(raised(
            "TypeError",
            "string indices must be integers, not 'str'",
        )),
        other => Err(raised(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

/// One `il_remind.listing` row: `(at, task, n, note, state, fired_at)`.
struct Rem {
    at: PyValue,
    task: PyValue,
    n: PyValue,
    note: PyValue,
    state: PyValue,
    fired_at: PyValue,
}

/// `of(task)`: the task's reminders as Python iterates them.
fn reminders_of(t: &PyValue) -> Result<&[PyValue], Fail> {
    let Some(r) = truthy_or(super::get_attr(t, "reminders").map_err(Fail::Raised)?) else {
        return Ok(&[]);
    };
    match r {
        PyValue::List(l) => Ok(l),
        // Iterating a dict or str yields strings; indexing one by a key raises.
        PyValue::Dict(_) | PyValue::Str(_) => Err(raised(
            "TypeError",
            "string indices must be integers, not 'str'",
        )),
        other => Err(raised(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

/// Orders by a key tuple as Python's `sorted` does; the first `TypeError` is kept.
fn sort_rows<T>(
    rows: &mut [T],
    key: impl Fn(&T) -> [&PyValue; 3],
    reverse: bool,
) -> Result<(), Fail> {
    let err = RefCell::new(None);
    rows.sort_by(|a, b| {
        let (ka, kb) = if reverse {
            (key(b), key(a))
        } else {
            (key(a), key(b))
        };
        for (x, y) in ka.iter().zip(kb.iter()) {
            match py_cmp(x, y) {
                Ok(Ordering::Equal) => {}
                Ok(o) => return o,
                Err(e) => {
                    err.borrow_mut().get_or_insert(e);
                    return Ordering::Equal;
                }
            }
        }
        Ordering::Equal
    });
    err.into_inner().map_or(Ok(()), |e| Err(Fail::Raised(e)))
}

/// `listing(st, now, with_done=True)`: every reminder, soonest first.
fn listing(st: &PyValue) -> Result<Vec<Rem>, Fail> {
    let mut rows = Vec::new();
    for t in st_tasks(st) {
        for r in reminders_of(t)? {
            item(r, "state")?;
            rows.push(Rem {
                task: item(t, "id")?.clone(),
                n: item(r, "n")?.clone(),
                at: item(r, "at")?.clone(),
                note: item(r, "note")?.clone(),
                state: item(r, "state")?.clone(),
                fired_at: get(r, "fired_at").cloned().unwrap_or(PyValue::Null),
            });
        }
    }
    sort_rows(&mut rows, |x| [&x.at, &x.task, &x.n], false)?;
    Ok(rows)
}

fn st_tasks(st: &PyValue) -> &[PyValue] {
    match get(st, "tasks") {
        Some(PyValue::List(l)) => l,
        _ => &[],
    }
}

/// `_dt(at) <= now`.
fn due(at: &PyValue, now: f64) -> Result<bool, Fail> {
    let PyValue::Str(s) = at else {
        return Err(raised(
            "TypeError",
            format!("strptime() argument 1 must be str, not {}", type_name(at)),
        ));
    };
    if let Some((us, _)) = crate::pystrptime::strptime(s, FMT) {
        return Ok((us as f64) / 1e6 <= now);
    }
    // `_strptime` matches a prefix first: text after a matching prefix is
    // "unconverted data". Range errors (a 30 February) read as "does not match".
    let cuts = s.char_indices().map(|(i, _)| i).skip(1).collect::<Vec<_>>();
    let msg = match cuts
        .iter()
        .rev()
        .find(|&&i| crate::pystrptime::strptime(&s[..i], FMT).is_some())
    {
        Some(&i) => format!("unconverted data remains: {}", &s[i..]),
        None => format!(
            "time data {} does not match format '{FMT}'",
            crate::pystr::py_repr(s)
        ),
    };
    Err(caught("ValueError", msg))
}

fn rem_key<'a>(r: &'a (Rem, &str)) -> [&'a PyValue; 3] {
    [&r.0.at, &r.0.task, &r.0.n]
}

/// `reminders(project, now)`: newest-first reminder rows.
fn reminders(path: &str, now: f64) -> Result<Vec<PyValue>, Fail> {
    let st = load_state(path)?;
    let mut out = Vec::new();
    for x in listing(&st)? {
        let is = |s: &str| matches!(&x.state, PyValue::Str(v) if v == s);
        let state = if is("done") {
            "acked"
        } else if is("fired") || due(&x.at, now)? {
            "open"
        } else {
            "upcoming"
        };
        out.push((x, state));
    }
    let (mut acked, mut live): (Vec<_>, Vec<_>) = out.into_iter().partition(|r| r.1 == "acked");
    sort_rows(&mut acked, |r| [&r.0.at, &r.0.at, &r.0.at], true)?;
    acked.truncate(ACKED_MAX);
    live.extend(acked);
    sort_rows(&mut live, rem_key, true)?;
    Ok(live
        .into_iter()
        .map(|(x, state)| {
            dict(vec![
                ("task", x.task),
                ("n", x.n),
                ("at", x.at),
                ("note", x.note),
                ("state", text(state)),
                ("fired_at", x.fired_at),
            ])
        })
        .collect())
}

/// `_tail_lines`: the file's last complete lines (at most 256 KiB read).
fn tail_lines(path: &str) -> std::io::Result<Vec<String>> {
    let mut f = std::fs::File::open(path)?;
    let size = f.seek(SeekFrom::End(0))?;
    f.seek(SeekFrom::Start(size.saturating_sub(TAIL_BYTES)))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let data = String::from_utf8_lossy(&buf);
    let mut lines: Vec<String> = crate::pystr::splitlines(&data)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if size > TAIL_BYTES && !lines.is_empty() {
        lines.remove(0);
    }
    Ok(lines)
}

/// `str(m.get(a) or m.get(b) or "")`.
fn str_or(m: &PyValue, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| get(m, k).filter(|v| truthy(v)))
        .map(py_str)
        .unwrap_or_default()
}

/// `messages(path, since)`: newest-first rows; lines without `ts` or text skipped.
fn messages(path: &str, since: &str) -> Result<Vec<PyValue>, Fail> {
    let lines = tail_lines(path).map_err(|e| {
        caught(
            crate::writers::os_class(&e),
            crate::writers::errno_text(&e, path),
        )
    })?;
    let mut rows: Vec<(String, PyValue)> = Vec::new();
    for ln in lines {
        let Ok(m) = crate::pyjson_load::loads(&ln) else {
            continue;
        };
        if !matches!(m, PyValue::Dict(_)) {
            return Err(Fail::Raised(ViewsError::new(
                "AttributeError",
                format!("'{}' object has no attribute 'get'", type_name(&m)),
            )));
        }
        let ts = str_or(&m, &["ts"]);
        let body = crate::pystr::strip(&str_or(&m, &["text"])).to_owned();
        if ts.is_empty() || body.is_empty() {
            continue;
        }
        let read = !since.is_empty() && ts.as_str() <= since;
        let row = dict(vec![
            ("ts", text(ts.clone())),
            ("sender", text(cut(&str_or(&m, &["sender", "session"]), 60))),
            ("kind", text(cut(&str_or(&m, &["kind"]), 30))),
            ("text", text(cut(&body, TEXT_MAX))),
            ("state", text(if read { "read" } else { "unread" })),
        ]);
        rows.push((ts, row));
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    rows.truncate(MESSAGES_MAX);
    Ok(rows.into_iter().map(|r| r.1).collect())
}

fn state_is(rows: &[PyValue], want: &str) -> i64 {
    rows.iter()
        .filter(|r| matches!(get(r, "state"), Some(PyValue::Str(s)) if s == want))
        .count() as i64
}

/// `build(il_project, inbox, since, now)` as JSON text. `il_state` is
/// `datg.paths(il_project)[1]`, or the `DatgError` text when resolving it
/// failed; `now` is epoch seconds.
///
/// # Errors
/// The exceptions the Python lets escape (the server answers 500): a ledger
/// task that is not a dict, a reminder or message of the wrong type, or
/// reminder keys that cannot be compared.
pub fn build(
    il_state: Result<&str, &str>,
    inbox: &str,
    since: &str,
    now: f64,
) -> Result<String, ViewsError> {
    let mut errors = Vec::new();
    let mut rem = Vec::new();
    let got = match il_state {
        Err(msg) => Err(caught("DatgError", msg)),
        Ok(p) if std::path::Path::new(p).is_file() => reminders(p, now),
        Ok(_) => Ok(Vec::new()),
    };
    match got {
        Ok(r) => rem = r,
        Err(Fail::Caught(class, msg)) => {
            errors.push(text(format!("reminders: {class}: {}", cut(&msg, 120))))
        }
        Err(Fail::Raised(e)) => return Err(e),
    }
    let mut msg = Vec::new();
    let path = join(inbox, "mcp-messages.jsonl");
    if std::path::Path::new(&path).is_file() {
        match messages(&path, since) {
            Ok(m) => msg = m,
            Err(Fail::Caught(class, m)) => {
                errors.push(text(format!("messages: {class}: {}", cut(&m, 120))))
            }
            Err(Fail::Raised(e)) => return Err(e),
        }
    }
    let (ro, mu) = (state_is(&rem, "open"), state_is(&msg, "unread"));
    Ok(dumps(&dict(vec![
        ("reminders", PyValue::List(rem)),
        ("messages", PyValue::List(msg)),
        (
            "counts",
            dict(vec![
                ("reminders_open", int(ro)),
                ("messages_unread", int(mu)),
                ("total", int(ro + mu)),
            ]),
        ),
        ("errors", PyValue::List(errors)),
    ])))
}
