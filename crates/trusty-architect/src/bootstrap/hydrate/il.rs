//! Reading one Intent Ledger for the report: `il_dir`, `run_datg`, `il_report`.
//!
//! Why: each PM's IL is read through `datg` (freshness, acts) and directly
//! (`state.json`, the `log.jsonl` tail); a broken IL must be named, never
//! abort the run.
//! What: [`il_dir`] finds a project's state directory, [`run_datg`] runs one
//! read-only datg verb, [`il_report`] builds one report object in the
//! script's key order. Departures: see [`crate::bootstrap`].
//! Test: `hydrate_goldens_replay_against_the_port`, `hydrate_shows_a_failed_acts_read`.

use std::path::{Component, Path, PathBuf};

use super::{Cx, LOG_TAIL, TIMEOUT, iso_epoch, iso_epoch_of};
use crate::il::Json;
use crate::ilcron::{Crash, list_of, no_get, type_name};
use crate::pystr::{splitlines, strip};

/// What a datg run printed: parsed `--json` rows, plain text, or nothing.
#[derive(Debug, Clone)]
pub(crate) enum DatgOut {
    /// The child failed, timed out, or its `--json` output did not parse.
    None,
    /// The stripped stdout of a plain verb.
    Text(String),
    /// One JSON value per non-blank line.
    Rows(Vec<Json>),
}

impl DatgOut {
    /// The rows, empty for anything else (`acts or []`).
    pub(crate) fn rows(&self) -> &[Json] {
        match self {
            DatgOut::Rows(r) => r,
            _ => &[],
        }
    }
}

/// `os.path.abspath(p)`: joined to the working directory, then normalised.
fn abspath(p: &str) -> PathBuf {
    let joined = match std::env::current_dir() {
        Ok(cwd) if !Path::new(p).is_absolute() => cwd.join(p),
        _ => PathBuf::from(p),
    };
    let mut out = PathBuf::from("/");
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
            _ => {}
        }
    }
    out
}

/// `il_dir(project, session)`: `datg/<session>/` holding a `state.json`, else
/// the legacy `datg/`, tried at `project` and up to three parents.
pub(crate) fn il_dir(project: &str, session: Option<&str>) -> Option<PathBuf> {
    let mut p = abspath(project);
    for _ in 0..4 {
        let base = p.join(".trusty-mpm").join("datg");
        if let Some(s) = session.filter(|s| !s.is_empty())
            && base.join(s).join("state.json").is_file()
        {
            return Some(base.join(s));
        }
        if base.join("state.json").is_file() {
            return Some(base);
        }
        match p.parent() {
            Some(up) if up != p => p = up.to_path_buf(),
            _ => break,
        }
    }
    None
}

/// `_sd(p)`: `p` when it holds `state.json`, else `p/.trusty-mpm/datg`.
pub(crate) fn sd(p: &Path) -> PathBuf {
    if p.join("state.json").is_file() {
        p.to_path_buf()
    } else {
        p.join(".trusty-mpm").join("datg")
    }
}

/// `run_datg(state_dir, args)`: `(output, exit code)`; `(None, 3)` when the child cannot run.
pub(crate) fn run_datg(cx: &Cx<'_>, state_dir: &Path, args: &[&str]) -> (DatgOut, i32) {
    let mut argv = cx.datg.clone();
    argv.push("--project".into());
    argv.push(cx.repo.to_string_lossy().into_owned());
    argv.push("--state-dir".into());
    argv.push(sd(state_dir).to_string_lossy().into_owned());
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    let Ok(r) = crate::bootstrap::run_child(&argv, Some(&cx.repo), cx.environ, Some(TIMEOUT))
    else {
        return (DatgOut::None, 3);
    };
    let out = strip(&r.stdout).to_owned();
    if !args.contains(&"--json") {
        return (DatgOut::Text(out), r.code);
    }
    let rows: Result<Vec<Json>, String> = splitlines(&out)
        .into_iter()
        .filter(|l| !strip(l).is_empty())
        .map(Json::parse)
        .collect();
    match rows {
        Ok(rows) => (DatgOut::Rows(rows), r.code),
        Err(_) => (DatgOut::None, if r.code == 0 { 2 } else { r.code }),
    }
}

/// `_log_events(state_dir, since)`: log records at or after the minute of `since`.
/// #12290: a log that exists but cannot be read is an `Err` (the script reads it as empty).
fn log_events(state_dir: &Path, since: f64) -> Result<Vec<crate::il::log::Rec>, String> {
    let path = state_dir.join("log.jsonl");
    let bytes = match super::read_tail(&path, LOG_TAIL) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(crate::writers::errno_text(&e, &path.to_string_lossy()));
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let floor = since - since.rem_euclid(60.0);
    Ok(splitlines(&text)
        .into_iter()
        .filter_map(crate::il::log::log_rec)
        .filter(|r| r.t.is_some_and(|t| t as f64 >= floor))
        .collect())
}

/// `"-T" in tid` with Python's `in` for each JSON type.
fn has_t(tid: &Json) -> Result<bool, Crash> {
    match tid {
        Json::Str(s) => Ok(s.contains("-T")),
        Json::Arr(a) => Ok(a.iter().any(|x| x == &Json::Str("-T".into()))),
        Json::Obj(m) => Ok(m.iter().any(|(k, _)| k == "-T")),
        v => Err(Crash::new(
            "TypeError",
            format!("argument of type '{}' is not iterable", type_name(v)),
        )),
    }
}

/// `titles.get(tid, "")` over `{t.get("id"): t.get("title", "")}`: the last task with that id.
fn title_of(tasks: &[Json], tid: &Json) -> Result<Json, Crash> {
    if matches!(tid, Json::Arr(_) | Json::Obj(_)) {
        let kind = type_name(tid);
        return Err(Crash::new(
            "TypeError",
            format!("unhashable type: '{kind}'"),
        ));
    }
    Ok(tasks
        .iter()
        .rev()
        .find(|t| t.get("id").unwrap_or(&Json::Null) == tid)
        .map_or_else(
            || Json::Str(String::new()),
            |t| {
                t.get("title")
                    .cloned()
                    .unwrap_or_else(|| Json::Str(String::new()))
            },
        ))
}

/// `len(v or [])`, with `TypeError` for a number.
fn py_len(v: Option<&Json>) -> Result<i64, Crash> {
    let n = match v {
        None => 0,
        Some(v) if !v.truthy() => 0,
        Some(Json::Arr(a)) => a.len(),
        Some(Json::Obj(m)) => m.len(),
        Some(Json::Str(s)) => s.chars().count(),
        Some(v) => {
            return Err(Crash::new(
                "TypeError",
                format!("object of type '{}' has no len()", type_name(v)),
            ));
        }
    };
    Ok(i64::try_from(n).unwrap_or(i64::MAX))
}

/// `x or default` for an optional JSON value.
fn or(v: Option<&Json>, default: Json) -> Json {
    v.filter(|x| x.truthy()).cloned().unwrap_or(default)
}

/// Loads `state.json` and checks the script's shape; the error is `str(e)`.
fn load_state(state_dir: &Path) -> Result<Json, String> {
    let st = crate::pyjson_file::load(&state_dir.join("state.json")).map_err(|e| match e {
        crate::pyjson_file::LoadError::NotFound(t) | crate::pyjson_file::LoadError::Other(t) => t,
    })?;
    let ok = matches!(st, Json::Obj(_))
        && matches!(st.get("tasks"), Some(Json::Arr(_)))
        && matches!(st.get("session"), None | Some(Json::Obj(_)));
    if ok { Ok(st) } else { Err("bad shape".into()) }
}

/// Why: one PM's (or the Architect's) changes since the window start.
/// What: `il_report(name, state_dir, since, now)`: `missing` without a state
/// dir, `error` when `state.json` does not load or has the wrong shape;
/// else freshness, acts since the window's minute, log opens/closes/updates,
/// tasks whose `pct` moved, the session's next / waiting_on / owed, and
/// `changed`. `Err` is an exception the script does not catch here.
/// Test: `hydrate_goldens_replay_against_the_port`, `hydrate_shows_a_failed_acts_read`,
/// `hydrate_names_an_unreadable_log`.
pub(crate) fn il_report(
    cx: &Cx<'_>,
    name: &str,
    state_dir: Option<&Path>,
    since: f64,
    now: f64,
) -> Result<Json, Crash> {
    let il = state_dir.map_or(Json::Null, |d| Json::Str(d.to_string_lossy().into_owned()));
    let mut rep = Json::Obj(vec![
        ("name".into(), name.into()),
        ("il".into(), il),
        ("status".into(), "ok".into()),
        ("changed".into(), false.into()),
    ]);
    let Some(dir) = state_dir else {
        rep.set("status", "missing");
        rep.set("error", "no .trusty-mpm/datg state.json");
        return Ok(rep);
    };
    let st = match load_state(dir) {
        Ok(st) => st,
        Err(e) => {
            rep.set("status", "error");
            rep.set("error", format!("state.json unreadable ({e})"));
            return Ok(rep);
        }
    };
    let (msg, code) = run_datg(cx, dir, &["fresh"]);
    let fresh = match code {
        0 => "fresh",
        1 => "stale",
        _ => "unknown",
    };
    rep.set("fresh", fresh);
    if code == 1 {
        let text = match msg {
            DatgOut::Text(t) => Json::Str(t),
            _ => Json::Null,
        };
        rep.set("fresh_note", text);
    }
    let window = format!("{}m", ((now - since).max(0.0) / 60.0).floor() as i64 + 2);
    let (rows, acode) = run_datg(cx, dir, &["acts", "--since", &window, "--json"]);
    let floor = since - since.rem_euclid(60.0);
    let mut acts = Vec::new();
    for a in rows.rows() {
        if !matches!(a, Json::Obj(_)) {
            return Err(no_get(a));
        }
        let ts = a.get("ts").cloned().unwrap_or(Json::Str(String::new()));
        if iso_epoch_of(Some(&ts))?.unwrap_or(0.0) >= floor {
            acts.push(a.clone());
        }
    }
    if acts.is_empty() && acode != 0 {
        rep.set("note", format!("acts read failed (exit {acode})"));
    }
    let tasks: &[Json] = st.arr("tasks");
    for t in tasks {
        if !matches!(t, Json::Obj(_)) {
            return Err(no_get(t));
        }
        if let Some(id @ (Json::Arr(_) | Json::Obj(_))) = t.get("id") {
            let kind = type_name(id);
            return Err(Crash::new(
                "TypeError",
                format!("unhashable type: '{kind}'"),
            ));
        }
    }
    let events = match log_events(dir, since) {
        Ok(ev) => ev,
        Err(e) => {
            // #12290: an unreadable log is a note, never an empty window.
            let prior = rep.get("note").map(Json::py_str);
            let text = format!("log.jsonl unreadable ({e})");
            rep.set(
                "note",
                prior.map_or(text.clone(), |p| format!("{p}; {text}")),
            );
            Vec::new()
        }
    };
    let (mut opened, mut closed, mut updates) = (Vec::new(), Vec::new(), 0i64);
    for ev in &events {
        let tid = ev
            .rec
            .get("id")
            .cloned()
            .unwrap_or(Json::Str(String::new()));
        let pair = |tid: &Json| -> Result<Json, Crash> {
            let note = match ev.rec.get("note").filter(|n| n.truthy()) {
                Some(n) => n.clone(),
                None => title_of(tasks, tid)?,
            };
            Ok(Json::Arr(vec![tid.clone(), note]))
        };
        match ev.kind.as_str() {
            "open" if has_t(&tid)? => opened.push(pair(&tid)?),
            "done" if has_t(&tid)? => closed.push(pair(&tid)?),
            "update" if ev.rec.get("note") != Some(&Json::Str("pulse".into())) => updates += 1,
            _ => {}
        }
    }
    let mut pct = Vec::new();
    for t in tasks {
        let at = crate::ctxwatch::py_str(Some(
            t.get("progress_at").unwrap_or(&Json::Str(String::new())),
        ));
        let moved = iso_epoch(&at).is_some_and(|pa| pa >= floor);
        let has_pct = !matches!(t.get("pct"), None | Some(Json::Null));
        if moved && has_pct && t.get("status") != Some(&Json::Str("done".into())) {
            let id = t.get("id").ok_or_else(|| Crash::new("KeyError", "'id'"))?;
            pct.push(Json::Arr(vec![
                id.clone(),
                t.get("pct").cloned().unwrap_or(Json::Null),
            ]));
        }
    }
    let ses = or(st.get("session"), Json::Obj(Vec::new()));
    let session_write = match ses.get("written_epoch") {
        Some(Json::Int(w)) => *w as f64 >= since,
        Some(Json::Bool(b)) => f64::from(u8::from(*b)) >= since,
        _ => false,
    };
    let mut waiting = Vec::new();
    for x in list_of(ses.get("waiting_on"))? {
        if !matches!(x, Json::Obj(_)) {
            return Err(no_get(x));
        }
        let (who, what) = (x.get("who"), x.get("what"));
        waiting.push(Json::Str(format!(
            "{}: {}",
            crate::ctxwatch::py_str(who),
            crate::ctxwatch::py_str(what)
        )));
    }
    let owed = py_len(ses.get("owed"))?;
    let changed = !opened.is_empty()
        || !closed.is_empty()
        || !pct.is_empty()
        || !acts.is_empty()
        || updates != 0
        || session_write;
    rep.set("opened", Json::Arr(opened));
    rep.set("closed", Json::Arr(closed));
    rep.set("pct", Json::Arr(pct));
    rep.set("updates", updates);
    rep.set("acts", Json::Arr(acts));
    rep.set("next", or(ses.get("next"), Json::Str(String::new())));
    rep.set("task", or(ses.get("task"), Json::Str(String::new())));
    rep.set("waiting_on", Json::Arr(waiting));
    rep.set("owed", owed);
    rep.set(
        "written_at",
        ses.get("written_at")
            .cloned()
            .unwrap_or(Json::Str(String::new())),
    );
    rep.set("changed", changed);
    Ok(rep)
}
