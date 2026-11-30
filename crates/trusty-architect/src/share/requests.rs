//! `share_requests.py`: the brief share queue (ar-T83).
//!
//! Why: only the Architect's main session may start the Slack and Notion MCP
//! servers, so the dashboard queues a share and the Architect sends it, then
//! closes the request; the poller raises one alert per queued request.
//! What: lines of `<inbox>/share-requests.jsonl` `{id, ts, target, project,
//! path, mb_id, title, status, [url, ext_id, error, done_at]}`, rewritten
//! whole under `flock` on `<file>.lock` through `<file>.tmp`. A line that is
//! not JSON is dropped on rewrite, as the script drops it. [`done`] also
//! appends `{ts, path, mb_id, target, url, ext_id}` to the share log.
//! Known gap: a line holding JSON that is not an object is kept and never
//! matches; the script fails on it with `AttributeError`.
//! Test: `share_requests_cli_matches_python_goldens`,
//! `share_requests_enqueue_dedupes_and_alert_rows_format`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::{ShareError, ShareJson, dict_set, lock, read_text, replace_file, with_suffix};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::py_repr;
use crate::pyval::{dumps, get, py_str, truthy};

/// The queue's file name under the inbox.
pub const FILE: &str = "share-requests.jsonl";
/// The share targets a request may name.
pub const TARGETS: [&str; 2] = ["slack", "notion"];

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

fn is(v: Option<&PyValue>, want: &str) -> bool {
    matches!(v, Some(PyValue::Str(x)) if x == want)
}

/// `r[key]`, `KeyError` when absent.
fn field<'a>(r: &'a PyValue, key: &str) -> Result<&'a PyValue, ShareError> {
    get(r, key).ok_or_else(|| ShareError::key(key))
}

/// `r.get(key) or default` as text.
fn or_text(r: &PyValue, key: &str, default: &str) -> String {
    match get(r, key) {
        Some(v) if truthy(v) => py_str(v),
        _ => default.to_owned(),
    }
}

/// `inbox_dir()`: `SUPERVISOR_INBOX_DIR`, else `<checkout>/inbox`.
pub fn inbox_dir(checkout: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    env("SUPERVISOR_INBOX_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| checkout.join("inbox"), PathBuf::from)
}

/// `log_path()`: `SHARE_LOG`, else `<checkout>/local/share-log.jsonl`.
pub fn log_path(checkout: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    env("SHARE_LOG").filter(|v| !v.is_empty()).map_or_else(
        || checkout.join("local").join("share-log.jsonl"),
        PathBuf::from,
    )
}

/// `requests_path(inbox)`.
pub fn requests_path(inbox: &Path) -> PathBuf {
    inbox.join(FILE)
}

/// `_read(path)`: each line that parses as JSON; `[]` when the file is absent.
fn read_rows(path: &Path) -> Result<Vec<PyValue>, ShareError> {
    let Some(text) = read_text(path)? else {
        return Ok(Vec::new());
    };
    Ok(text
        .split_inclusive('\n')
        .filter_map(|ln| loads(ln).ok())
        .collect())
}

fn write_rows(path: &Path, rows: &[PyValue]) -> Result<(), ShareError> {
    let text: String = rows.iter().map(|r| dumps(r, None, true) + "\n").collect();
    replace_file(path, &text)
}

fn queue_lock(path: &Path) -> Result<crate::ledger::store::FlockGuard, ShareError> {
    lock(&with_suffix(path, ".lock"))
}

/// `enqueue(inbox, target, project, path, mb_id, title)`: (request, created).
/// A queued request for the same project, path and target comes back as is.
/// `now` is the `ts` text and `hex8` the eight hex digits after `sr`.
///
/// # Errors
/// A queue that cannot be read, locked or written.
#[allow(clippy::too_many_arguments)] // the script's six arguments plus the clock and the id source
pub fn enqueue(
    inbox: &Path,
    target: &str,
    project: &str,
    path: &str,
    mb_id: Option<&str>,
    title: &str,
    now: &str,
    hex8: &dyn Fn() -> String,
) -> Result<(ShareJson, bool), ShareError> {
    let p = requests_path(inbox);
    let _guard = queue_lock(&p)?;
    let mut rows = read_rows(&p)?;
    for r in &rows {
        if is(get(r, "status"), "queued")
            && is(get(r, "target"), target)
            && is(get(r, "project"), project)
            && is(get(r, "path"), path)
        {
            return Ok((ShareJson(r.clone()), false));
        }
    }
    let req = PyValue::Dict(vec![
        ("id".into(), s(&format!("sr{}", hex8()))),
        ("ts".into(), s(now)),
        ("target".into(), s(target)),
        ("project".into(), s(project)),
        ("path".into(), s(path)),
        ("mb_id".into(), s(mb_id.unwrap_or_default())),
        ("title".into(), s(title)),
        ("status".into(), s("queued")),
    ]);
    rows.push(req.clone());
    write_rows(&p, &rows)?;
    Ok((ShareJson(req), true))
}

fn queued_rows(inbox: &Path) -> Result<Vec<PyValue>, ShareError> {
    Ok(read_rows(&requests_path(inbox))?
        .into_iter()
        .filter(|r| is(get(r, "status"), "queued"))
        .collect())
}

/// `queued(inbox)`: the requests still waiting, in file order.
///
/// # Errors
/// A queue that cannot be read.
pub fn queued(inbox: &Path) -> Result<Vec<ShareJson>, ShareError> {
    Ok(queued_rows(inbox)?.into_iter().map(ShareJson).collect())
}

/// `alert_rows(inbox)`: `(id, "<target> <mb_id or -> <title>")` per queued
/// request, the poller's `share_request` alerts (fingerprint = id).
///
/// # Errors
/// [`ShareError::Key`] for a request lacking `id`, `target` or `title`.
pub fn alert_rows(inbox: &Path) -> Result<Vec<(String, String)>, ShareError> {
    queued_rows(inbox)?
        .iter()
        .map(|r| -> Result<(String, String), ShareError> {
            let id = py_str(field(r, "id")?);
            let target = py_str(field(r, "target")?);
            let mb = or_text(r, "mb_id", "-");
            Ok((id, format!("{target} {mb} {}", py_str(field(r, "title")?))))
        })
        .collect()
}

/// `for_doc(inbox, project, path)`: every request for this brief, any status.
///
/// # Errors
/// A queue that cannot be read.
pub fn for_doc(inbox: &Path, project: &str, path: &str) -> Result<Vec<ShareJson>, ShareError> {
    Ok(read_rows(&requests_path(inbox))?
        .into_iter()
        .filter(|r| is(get(r, "project"), project) && is(get(r, "path"), path))
        .map(ShareJson)
        .collect())
}

/// `last_shares(project, path, lp)`: `{target: {url, ext_id, ts}}` of the
/// newest share-log entry per target, in first-seen target order.
///
/// # Errors
/// A log that cannot be read.
pub fn last_shares(project: &str, path: &str, log: &Path) -> Result<ShareJson, ShareError> {
    let key = format!("{project}/{path}");
    let mut out = PyValue::Dict(Vec::new());
    for r in read_rows(log)? {
        let Some(PyValue::Str(target)) = get(&r, "target") else {
            continue;
        };
        if !is(get(&r, "path"), &key) || !TARGETS.contains(&target.as_str()) {
            continue;
        }
        let text = |k: &str| get(&r, k).cloned().unwrap_or_else(|| s(""));
        let entry = PyValue::Dict(vec![
            ("url".into(), text("url")),
            ("ext_id".into(), text("ext_id")),
            ("ts".into(), text("ts")),
        ]);
        dict_set(&mut out, target, entry);
    }
    Ok(ShareJson(out))
}

/// `_close(inbox, rid, **fields)`: sets `fields` on a queued request.
fn close(inbox: &Path, rid: &str, fields: Vec<(&str, PyValue)>) -> Result<PyValue, ShareError> {
    let p = requests_path(inbox);
    let _guard = queue_lock(&p)?;
    let mut rows = read_rows(&p)?;
    let Some(at) = rows.iter().position(|r| is(get(r, "id"), rid)) else {
        return Err(ShareError::Key(py_repr(rid)));
    };
    let status = get(&rows[at], "status").cloned().unwrap_or(PyValue::Null);
    if !is(Some(&status), "queued") {
        return Err(ShareError::Value(format!(
            "{rid} is already {}",
            py_str(&status)
        )));
    }
    for (k, v) in fields {
        dict_set(&mut rows[at], k, v);
    }
    write_rows(&p, &rows)?;
    Ok(rows[at].clone())
}

/// `done(inbox, rid, url, ext_id, lp)`: closes the request as `done` and
/// appends its share-log line.
///
/// # Errors
/// [`ShareError::Key`] for an unknown id or a request lacking `project`,
/// `path` or `target` (the request stays closed, as in the script);
/// [`ShareError::Value`] when it is not queued; a file failure.
pub fn done(
    inbox: &Path,
    rid: &str,
    url: &str,
    ext_id: &str,
    log: &Path,
    now: &str,
) -> Result<ShareJson, ShareError> {
    let fields = vec![
        ("status", s("done")),
        ("url", s(url)),
        ("ext_id", s(ext_id)),
        ("done_at", s(now)),
    ];
    let r = close(inbox, rid, fields)?;
    let dir = log
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| ShareError::Os("[Errno 2] No such file or directory: ''".into()))?;
    let os = |p: &Path, e: std::io::Error| ShareError::Os(format!("{}: {e}", p.display()));
    fs::create_dir_all(dir).map_err(|e| os(dir, e))?;
    // The script opens the log before it builds the line, so a request
    // lacking `project` still leaves an empty log behind.
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|e| os(log, e))?;
    let project = py_str(field(&r, "project")?);
    let path = py_str(field(&r, "path")?);
    let mb_id = get(&r, "mb_id").cloned().unwrap_or_else(|| s(""));
    let target = field(&r, "target")?.clone();
    let line = PyValue::Dict(vec![
        ("ts".into(), s(now)),
        ("path".into(), s(&format!("{project}/{path}"))),
        ("mb_id".into(), mb_id),
        ("target".into(), target),
        ("url".into(), s(url)),
        ("ext_id".into(), s(ext_id)),
    ]);
    f.write_all((dumps(&line, None, true) + "\n").as_bytes())
        .map_err(|e| os(log, e))?;
    Ok(ShareJson(r))
}

/// `fail(inbox, rid, error)`: closes the request as `failed`, the error cut to 300 characters.
///
/// # Errors
/// As [`done`]'s close step.
pub fn fail(inbox: &Path, rid: &str, error: &str, now: &str) -> Result<ShareJson, ShareError> {
    let cut: String = error.chars().take(300).collect();
    let fields = vec![
        ("status", s("failed")),
        ("error", s(&cut)),
        ("done_at", s(now)),
    ];
    close(inbox, rid, fields).map(ShareJson)
}
