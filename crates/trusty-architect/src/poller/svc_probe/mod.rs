//! `svc_probe.poll` (#12294 C4a, freeze 052219389e): the read-only error
//! probe for running services.
//!
//! Why: a chat page that answered 200 listed five assistants as `idle` while
//! no assistant daemon ran; a page that loads is not a working service.
//! What: [`poll`] runs [`probe`] over `checks.services`: per service, a
//! process `<binary> <subcommand> <id>` for every assistant the chat server
//! lists (its fallback list when it does not answer), each route's expected
//! status, and the new whole lines of each log counted by class. A process or
//! route failure alerts after `confirm_cycles` failures in a row; a log class
//! at an alert level alerts at once. One `svc_error` alert per fingerprint; a
//! passing check clears it, a log class clears after `quiet_s` quiet. The
//! state file (log offsets, open, pending) is written unless a dry run.
//! Unwired: the Python poller stays the live writer until the cutover
//! (#12301). `ps` and the loopback GET are the caller's ([`ProbeIo`]).
//! Known gaps: a malformed state or checks file differs where the script
//! raises: a non-object `open`, `pending` or `logs` entry is replaced, a
//! non-numeric `expect` or `confirm_cycles` reads as its default, an assistant
//! id that is not a string is skipped.
//! Test: `svc_probe_matches_the_freeze_goldens`.

mod text;

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::architect_config::Env;
use crate::classify::{Alert, alert};
use text::{hash_str, level_of, normalise};

/// The alert kind.
pub const KIND: &str = "svc_error";
/// A first log read looks at this many trailing bytes only.
pub const FIRST_READ_BYTES: u64 = 256 * 1024;
/// One log read takes at most this many bytes.
pub const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;

/// An exception the probe does not catch: `Class: message`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SvcProbeError(pub String);

fn key_error(k: &str) -> SvcProbeError {
    SvcProbeError(format!("KeyError: {}", crate::pystr::py_repr(k)))
}

/// The probe's read-only inputs (the script's `io`).
pub struct ProbeIo<'a> {
    /// `ps -axo command=`: every process's command line, or the uncaught error line.
    pub ps: &'a mut dyn FnMut() -> Result<Vec<String>, String>,
    /// A loopback GET: `(status or 0, body)`.
    pub http: &'a mut dyn FnMut(&str) -> (i64, String),
    /// `~` for the log templates.
    pub home: &'a Path,
}

/// `checks_path()`: `SVC_PROBE_CHECKS`, else `<root>/local/error-factory/checks.json`.
pub fn checks_path(root: &Path, env: Env<'_>) -> PathBuf {
    env("SVC_PROBE_CHECKS")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || root.join("local/error-factory/checks.json"),
            PathBuf::from,
        )
}

/// `state_path()`: `SVC_PROBE_STATE`, else `<root>/local/error-factory/svc-probe-state.json`.
pub fn state_path(root: &Path, env: Env<'_>) -> PathBuf {
    env("SVC_PROBE_STATE")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || root.join("local/error-factory/svc-probe-state.json"),
            PathBuf::from,
        )
}

/// `_load(path)`: the file's object, `{}` when missing, unreadable or not an object.
pub fn load(path: &Path) -> Map<String, Value> {
    let text = std::fs::read(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok());
    match text.map(|t| serde_json::from_str::<Value>(&t)) {
        Some(Ok(Value::Object(m))) => m,
        _ => Map::new(),
    }
}

/// `str(v)` for a value printed in a detail.
fn py_text(v: Option<&Value>, default: &str) -> String {
    match v {
        None => default.to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) => "None".to_owned(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_owned(),
        Some(other) => other.to_string(),
    }
}

/// `int(v)` for the small integer fields; a non-number reads as `default`.
fn int_or(v: Option<&Value>, default: i64) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(default),
        Some(Value::String(s)) => crate::poller::pyfmt::py_int(s).unwrap_or(default),
        Some(Value::Bool(b)) => i64::from(*b),
        _ => default,
    }
}

fn s_of<'v>(v: &'v Value, k: &str, default: &'v str) -> &'v str {
    v.get(k).and_then(Value::as_str).unwrap_or(default)
}

/// `listed_assistants(svc, http)`: the chat server's ids, else the fallback list.
fn listed_assistants(
    svc: &Value,
    url: &str,
    http: &mut dyn FnMut(&str) -> (i64, String),
) -> Vec<String> {
    let (status, body) = http(url);
    if status == 200
        && let Ok(Value::Object(doc)) = serde_json::from_str::<Value>(&body)
    {
        let ids: Vec<String> = doc
            .get("assistants")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| {
                a.get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_owned)
            .collect();
        if !ids.is_empty() {
            return ids;
        }
    }
    svc.get("fallback_assistants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|v| py_text(Some(v), ""))
        .collect()
}

/// `has_process(lines, binary, sub, ident)`: consecutive tokens `<.../binary> <sub> <ident>`.
fn has_process(lines: &[String], binary: &str, sub: &str, ident: &str) -> bool {
    lines.iter().any(|ln| {
        let t: Vec<&str> = ln
            .split(crate::pystr::is_space)
            .filter(|x| !x.is_empty())
            .collect();
        t.windows(3)
            .any(|w| w[1] == sub && w[2] == ident && w[0].rsplit('/').next() == Some(binary))
    })
}

/// `real_read(path, offset, limit)`'s bytes: at most `limit` from `offset`, read through a seek.
/// Test: `svc_probe_reads_at_most_eight_mib_of_an_over_cap_log`, `gh_limit_reads_at_most_eight_mib_of_an_over_cap_log`.
///
/// # Errors
/// A file that does not open, seek or read (a directory reads as an error).
pub(crate) fn read_window(path: &Path, offset: u64, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::new();
    f.take(limit).read_to_end(&mut data)?;
    Ok(data)
}

/// `tail_log(path, st, io_read)`: new whole lines since the stored offset,
/// and whether the file exists; updates `st["offset"]`.
fn tail_log(path: &Path, st: &mut Map<String, Value>) -> (Vec<String>, bool) {
    let first = !st.contains_key("offset");
    let mut offset = int_or(st.get("offset"), 0).max(0) as u64;
    let Ok(size) = std::fs::metadata(path).map(|m| m.len()) else {
        return (Vec::new(), false);
    };
    if first {
        offset = size.saturating_sub(FIRST_READ_BYTES);
    } else if size < offset {
        offset = 0;
    }
    // `real_read` answers a file it cannot open (a directory) as missing.
    // #12294: seek to the offset and read at most MAX_READ_BYTES, as `real_read` does; never the whole file.
    let Ok(data) = read_window(path, offset, MAX_READ_BYTES) else {
        return (Vec::new(), false);
    };
    let Some(cut) = data.iter().rposition(|b| *b == b'\n') else {
        st.insert("offset".into(), json!(offset));
        return (Vec::new(), true);
    };
    st.insert("offset".into(), json!(offset + cut as u64 + 1));
    let text = String::from_utf8_lossy(&data[..=cut]);
    let mut lines: Vec<String> = crate::pystr::splitlines(&text)
        .into_iter()
        .map(str::to_owned)
        .collect();
    if first && offset > 0 && !lines.is_empty() {
        lines.remove(0); // the first line of the window may be partial
    }
    (lines, true)
}

/// One failing check: its detail and how many failures in a row open it.
struct Failing {
    detail: String,
    confirm: i64,
}

/// `run_service(svc, state, now, io)`: the service's failing checks, by fingerprint, in order.
fn run_service(
    svc: &Value,
    state: &mut Map<String, Value>,
    io: &mut ProbeIo<'_>,
) -> Result<Vec<(String, Failing)>, SvcProbeError> {
    let sid = py_text(Some(svc.get("id").ok_or_else(|| key_error("id"))?), "");
    let url = py_text(
        Some(
            svc.get("assistants_url")
                .ok_or_else(|| key_error("assistants_url"))?,
        ),
        "",
    );
    let ids = listed_assistants(svc, &url, io.http);
    let ps = (io.ps)().map_err(SvcProbeError)?;
    let empty = json!({});
    let p = svc.get("process").unwrap_or(&empty);
    let (binary, sub) = (s_of(p, "binary", "ta"), s_of(p, "subcommand", "ask-daemon"));
    let owner = py_text(svc.get("owner"), "?");
    let confirm = int_or(svc.get("confirm_cycles"), 2);
    let mut failing: Vec<(String, Failing)> = Vec::new();
    for ident in &ids {
        if !has_process(&ps, binary, sub, ident) {
            let cmd = format!("{binary} {sub} {ident}");
            let detail = format!(
                "{sid} (owner {owner}): no process `{cmd}`; the chat page can still list `{ident}` as idle"
            );
            put(
                &mut failing,
                format!("{sid}:process:{ident}"),
                Failing { detail, confirm },
            );
        }
    }
    for r in svc
        .get("routes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let rurl = py_text(Some(r.get("url").ok_or_else(|| key_error("url"))?), "");
        let (status, _) = (io.http)(&rurl);
        // The report row reads `id` whether the route answers or not.
        let rid = py_text(Some(r.get("id").ok_or_else(|| key_error("id"))?), "");
        let expect = r.get("expect");
        if status != int_or(expect, 200) {
            let gave = if status == 0 {
                "no answer".to_owned()
            } else {
                status.to_string()
            };
            let detail = format!(
                "{sid} (owner {owner}): route {rid} {rurl} gave {gave}, expected {}",
                py_text(expect, "200")
            );
            put(
                &mut failing,
                format!("{sid}:route:{rid}"),
                Failing { detail, confirm },
            );
        }
    }
    let levels: Vec<String> = match svc.get("alert_levels").and_then(Value::as_array) {
        Some(a) => a.iter().map(|v| py_text(Some(v), "")).collect(),
        None => vec!["ERROR".to_owned()],
    };
    let benign: Vec<String> = svc
        .get("benign")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|v| py_text(Some(v), ""))
        .collect();
    let mut paths: Vec<String> = Vec::new();
    for tpl in svc
        .get("logs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let tpl = py_text(Some(tpl), "");
        if tpl.contains("{id}") {
            paths.extend(
                ids.iter()
                    .map(|i| expanduser(&tpl.replace("{id}", i), io.home)),
            );
        } else {
            paths.push(expanduser(&tpl, io.home));
        }
    }
    let lstate = obj_entry(state, "logs");
    for path in paths {
        let st = obj_entry(lstate, &path);
        let (lines, _) = tail_log(Path::new(&path), st);
        // (class, level, count, benign) in first-seen order.
        let mut classes: Vec<(String, &'static str, i64, bool)> = Vec::new();
        for ln in &lines {
            let lv = level_of(ln);
            if !levels.iter().any(|l| l == lv) && lv != "WARN" && lv != "WARNING" {
                continue;
            }
            let cls = normalise(ln);
            match classes.iter_mut().find(|c| c.0 == cls) {
                Some(c) => c.2 += 1,
                None => classes.push((cls, lv, 1, benign.iter().any(|b| ln.contains(b.as_str())))),
            }
        }
        classes.sort_by_key(|c| -c.2);
        let base = path.rsplit('/').next().unwrap_or(&path).to_owned();
        for (cls, lv, n, is_benign) in classes {
            if levels.iter().any(|l| l == lv) && !is_benign {
                let head: String = cls.chars().take(140).collect();
                let detail = format!("{sid} (owner {owner}): new error in {base} x{n}: {head}");
                let fp = format!(
                    "{sid}:log:{base}:{}",
                    u64::from(hash_str(&cls)) % 10_000_000_000
                );
                put(&mut failing, fp, Failing { detail, confirm: 1 });
            }
        }
    }
    Ok(failing)
}

/// `os.path.expanduser` with `home` for `~`.
fn expanduser(p: &str, home: &Path) -> String {
    match p.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", home.display())
        }
        _ => p.to_owned(),
    }
}

/// `d.setdefault(k, {})`; a stored non-object is replaced (the script raises
/// `AttributeError` on it later).
fn obj_entry<'m>(d: &'m mut Map<String, Value>, k: &str) -> &'m mut Map<String, Value> {
    if !d.get(k).is_some_and(Value::is_object) {
        d.insert(k.to_owned(), json!({}));
    }
    d.get_mut(k)
        .and_then(Value::as_object_mut)
        .expect("the entry was made an object above")
}

/// `failing[fp] = f`: a repeated fingerprint keeps its first position, the last value.
fn put(failing: &mut Vec<(String, Failing)>, fp: String, f: Failing) {
    match failing.iter_mut().find(|x| x.0 == fp) {
        Some(slot) => slot.1 = f,
        None => failing.push((fp, f)),
    }
}

/// `probe(checks, state, now, io)`: the new `(fingerprint, detail)` pairs;
/// updates `open`, `pending` and `logs` in `state`.
///
/// Why: one alert per fingerprint, confirmed, and cleared when it passes.
/// What: see the module doc; an open fingerprint of a service no longer
/// configured stays open.
/// Test: `svc_probe_matches_the_freeze_goldens`.
///
/// # Errors
/// What the script lets through: a service without `id` or
/// `assistants_url`, a route without `url` or `id`, a failing `ps`.
pub fn probe(
    checks: &Map<String, Value>,
    state: &mut Map<String, Value>,
    now: f64,
    io: &mut ProbeIo<'_>,
) -> Result<Vec<(String, String)>, SvcProbeError> {
    obj_entry(state, "open");
    obj_entry(state, "pending");
    let mut failing: Vec<(String, Failing)> = Vec::new();
    let mut scopes: Vec<(String, f64)> = Vec::new();
    for svc in checks
        .get("services")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for (fp, f) in run_service(svc, state, io)? {
            put(&mut failing, fp, f);
        }
        scopes.push((
            py_text(svc.get("id"), ""),
            int_or(svc.get("quiet_s"), 86_400) as f64,
        ));
    }
    let mut new = Vec::new();
    for (fp, f) in &failing {
        let open = obj_entry(state, "open");
        if let Some(Value::Object(o)) = open.get_mut(fp) {
            let count = int_or(o.get("count"), 1) + 1;
            o.insert("last".into(), json!(now));
            o.insert("count".into(), json!(count));
            obj_entry(state, "pending").remove(fp);
            continue;
        }
        let pending = obj_entry(state, "pending");
        let n = int_or(pending.get(fp), 0) + 1;
        if n >= f.confirm {
            pending.remove(fp);
            let row = json!({"first": now, "last": now, "count": 1, "detail": f.detail});
            obj_entry(state, "open").insert(fp.clone(), row);
            new.push((fp.clone(), f.detail.clone()));
        } else {
            pending.insert(fp.clone(), json!(n));
        }
    }
    let failing_fp = |fp: &str| failing.iter().any(|x| x.0 == fp);
    obj_entry(state, "pending").retain(|fp, _| failing_fp(fp));
    obj_entry(state, "open").retain(|fp, row| {
        let scope = scopes
            .iter()
            .find(|(sid, _)| fp.starts_with(&format!("{sid}:")));
        let Some((_, quiet)) = scope else { return true };
        if failing_fp(fp) {
            return true;
        }
        let last = row.get("last").and_then(Value::as_f64).unwrap_or(0.0);
        fp.contains(":log:") && now - last < *quiet
    });
    Ok(new)
}

/// `json.dump(state, indent=1, sort_keys=True)`, ASCII-escaped.
fn dump_state(state: &Map<String, Value>) -> String {
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, fmt);
    let _ = serde::Serialize::serialize(state, &mut ser);
    crate::gh_limit::pyconv::ascii(&String::from_utf8_lossy(&buf))
}

/// The poll step: the new `svc_error` alerts; the state file is saved unless `dry_run`.
///
/// Why: see the module doc.
/// What: `state = _load(state_file)`; [`probe`]; then `last_run = now` and an
/// atomic write (`<file>.<pid>.tmp`, directories made) unless `dry_run`.
/// Test: `svc_probe_matches_the_freeze_goldens`.
///
/// # Errors
/// [`probe`]'s errors, and a failed state write (`OSError` text).
pub fn poll(
    now: f64,
    dry_run: bool,
    checks: &Map<String, Value>,
    state_file: &Path,
    io: &mut ProbeIo<'_>,
) -> Result<Vec<Alert>, SvcProbeError> {
    let mut state = load(state_file);
    let new = probe(checks, &mut state, now, io)?;
    if !dry_run {
        state.insert("last_run".into(), json!(now));
        crate::gh_limit::poll::atomic_write(state_file, &dump_state(&state), true)
            .map_err(|e| SvcProbeError(e.to_string()))?;
    }
    Ok(new
        .into_iter()
        .map(|(fp, detail)| alert(KIND, &fp, &detail, "", "", now))
        .collect())
}
