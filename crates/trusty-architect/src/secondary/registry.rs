//! The secondary-user registry and the live request context (#12286).
//!
//! Why: Guards A and B read the per-user whitelist from `registry.json` and
//! the live request from `current.json`; both must fail closed on any file
//! the script would refuse, with the script's words.
//! What: [`load_registry`] is `load_registry` with `_validate_user`'s checks
//! in order; [`load_context`] is `load_context`. Each error carries the text
//! `str(e)` gives, and the `repr()` the callers print.
//! Test: the `reg-*` and `ctx-*` goldens in `tests/secondary_parity.rs`.

use std::path::Path;

use super::fsio::{exists, read_text};
use super::pyerr::PyErr;
use super::time::{Stamp, parse_value};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{get, truthy, type_name};

/// `CLASSES`: `ops` is not representable (SU-14).
pub(crate) const CLASSES: [&str; 4] = ["research", "ticketing", "review", "code"];
/// `PROD_CRITICAL`: sessions that need a `session_acks` entry (SU-13).
const PROD_CRITICAL: [&str; 1] = ["tm-mcp-services-02"];

/// One validated registry user.
#[derive(Debug, Clone)]
pub(crate) struct User {
    pub(crate) name: String,
    pub(crate) active: bool,
    /// The Google Chat sender, `users/<id>`; `None` when the entry has none or
    /// a malformed one, which then matches no request (#13886).
    pub(crate) sender_id: Option<String>,
    /// Each channel's kind and id (#13886).
    pub(crate) channels: Vec<(String, String)>,
    /// The channel ids (`_ids`).
    pub(crate) channel_ids: Vec<String>,
    pub(crate) sessions: Vec<String>,
    pub(crate) classes: Vec<String>,
    /// `user.get("palaces", [])`, any JSON values.
    pub(crate) palaces: Vec<PyValue>,
}

/// `RegistryError` / `ContextError`: one message.
pub(crate) fn named(class: &str, text: &str) -> PyErr {
    PyErr::msg(class, text)
}

fn reg(text: &str) -> PyErr {
    named("RegistryError", text)
}

fn strs(v: Option<&PyValue>) -> Option<Vec<String>> {
    match v? {
        PyValue::List(items) => items
            .iter()
            .map(|x| match x {
                PyValue::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// Whether `s` is `users/[A-Za-z0-9_-]{1,64}`, a Google Chat user.
pub(crate) fn is_sender(s: &str) -> bool {
    s.strip_prefix("users/").is_some_and(|id| {
        (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    })
}

/// The entry's `sender_id` when it is well formed. One typo must not make the
/// whole registry unusable for the old commands (#13886).
fn sender_of(u: &PyValue) -> Option<String> {
    match get(u, "sender_id") {
        Some(PyValue::Str(s)) if is_sender(s) => Some(s.clone()),
        _ => None,
    }
}

fn validate(u: &PyValue) -> Result<User, PyErr> {
    let name = match get(u, "name") {
        Some(PyValue::Str(n)) if !n.is_empty() => n.clone(),
        _ => return Err(reg("user entry without a name")),
    };
    let status = match get(u, "status") {
        Some(PyValue::Str(s)) if s == "active" || s == "suspended" => s.clone(),
        _ => return Err(reg(&format!("{name}: bad status"))),
    };
    let channels = match get(u, "channels") {
        Some(PyValue::List(chans)) => chans
            .iter()
            .map(|c| match (get(c, "kind"), get(c, "id")) {
                (Some(PyValue::Str(kind)), Some(PyValue::Str(id))) if !id.is_empty() => {
                    Some((kind.clone(), id.clone()))
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>(),
        _ => None,
    }
    .ok_or_else(|| reg(&format!("{name}: bad channels")))?;
    let glob = |s: &str| s.contains(['*', '?', '[', ']']);
    let sessions = strs(get(u, "sessions"))
        .filter(|ss| ss.iter().all(|s| !s.is_empty() && !glob(s)))
        .ok_or_else(|| reg(&format!("{name}: sessions must be explicit names (SU-10)")))?;
    let classes = strs(get(u, "classes"))
        .filter(|cs| cs.iter().all(|c| CLASSES.contains(&c.as_str())))
        .ok_or_else(|| {
            let list: Vec<String> = CLASSES.iter().map(|c| format!("'{c}'")).collect();
            reg(&format!(
                "{name}: classes must be among ({}) (SU-14)",
                list.join(", ")
            ))
        })?;
    let acks = get(u, "session_acks");
    let palaces = match get(u, "palaces") {
        None => Some(Vec::new()),
        Some(PyValue::List(p)) => Some(p.clone()),
        Some(_) => None,
    };
    let (Some(palaces), true) = (palaces, acks.is_none_or(|a| matches!(a, PyValue::Dict(_))))
    else {
        return Err(reg(&format!("{name}: bad session_acks or palaces")));
    };
    for s in &sessions {
        if PROD_CRITICAL.contains(&s.as_str()) && !acks.and_then(|a| get(a, s)).is_some_and(truthy)
        {
            return Err(reg(&format!(
                "{name}: {s} is production-critical and has no D ack (SU-13)"
            )));
        }
    }
    Ok(User {
        name,
        active: status == "active",
        sender_id: sender_of(u),
        channel_ids: channels.iter().map(|(_, id)| id.clone()).collect(),
        channels,
        sessions,
        classes,
        palaces,
    })
}

/// `load_registry(d, require_enabled)`: the users, each name once (the last
/// entry of a repeated name wins, as `{u["name"]: u}` keeps it).
///
/// # Errors
/// `RegistryError` with the script's message.
pub(crate) fn load_registry(d: &Path, require_enabled: bool) -> Result<Vec<User>, PyErr> {
    let mut out: Vec<User> = Vec::new();
    for user in load_entries(d, require_enabled)? {
        match out.iter_mut().find(|x| x.name == user.name) {
            Some(slot) => *slot = user,
            None => out.push(user),
        }
    }
    Ok(out)
}

/// Why: #13886: a separate run belongs to one person, so nothing about who sent
/// a message may be guessed: an id in two entries, or a name in two entries,
/// is nobody.
/// What: the name of the one active user with this `sender` and with a channel
/// of this `kind` and `space`; `None` for anyone else, for no sender and for a
/// malformed one. It looks at every entry, before repeated names are merged.
/// Test: `only_one_exact_sender_matches` (tests/secondary_run_record.rs).
///
/// # Errors
/// As [`load_registry`] with `require_enabled`.
pub(crate) fn match_sender(
    d: &Path,
    sender: Option<&str>,
    kind: &str,
    space: &str,
) -> Result<Option<String>, PyErr> {
    let entries = load_entries(d, true)?;
    if sender.is_none_or(|s| !is_sender(s)) {
        return Ok(None);
    }
    let hits: Vec<&User> = entries
        .iter()
        .filter(|u| u.sender_id.as_deref() == sender)
        .collect();
    let [hit] = hits[..] else {
        return Ok(None);
    };
    let once = entries.iter().filter(|u| u.name == hit.name).count() == 1;
    let here = hit.channels.iter().any(|(k, id)| k == kind && id == space);
    Ok((once && hit.active && here).then(|| hit.name.clone()))
}

/// Every entry of the registry, in its order, repeated names included.
fn load_entries(d: &Path, require_enabled: bool) -> Result<Vec<User>, PyErr> {
    let path = d.join("registry.json");
    let text = read_text(&path).map_err(|e| {
        if e.class == "FileNotFoundError" {
            reg("registry missing")
        } else {
            reg(&format!("registry unreadable: {}", e.text))
        }
    })?;
    let raw = loads(&text).map_err(|e| reg(&format!("registry unreadable: {}", e.py_str())))?;
    let version_one = matches!(
        get(&raw, "version"),
        Some(PyValue::Int(crate::pyjson_load::PyInt::Small(1)) | PyValue::Bool(true))
    ) || matches!(get(&raw, "version"), Some(PyValue::Float(f)) if *f == 1.0);
    let Some(PyValue::List(users)) = get(&raw, "users").filter(|_| version_one) else {
        return Err(reg("registry malformed"));
    };
    if require_enabled && !matches!(get(&raw, "enabled"), Some(PyValue::Bool(true))) {
        return Err(reg("facility disabled"));
    }
    let out = users.iter().map(validate).collect::<Result<Vec<_>, _>>()?;
    if users.is_empty() && require_enabled {
        return Err(reg("registry has no users"));
    }
    Ok(out)
}

/// The live request (`current.json`), its strings validated.
#[derive(Debug, Clone)]
pub(crate) struct Context {
    pub(crate) request_id: String,
    pub(crate) user: String,
    pub(crate) channel: String,
}

fn ctx_err(e: &PyErr) -> PyErr {
    named("ContextError", &format!("context unusable: {}", e.repr))
}

fn field<'a>(ctx: &'a PyValue, key: &str) -> Result<&'a PyValue, PyErr> {
    match ctx {
        PyValue::Dict(_) => get(ctx, key).ok_or_else(|| PyErr::key(key)),
        other => Err(PyErr::not_subscriptable(type_name(other))),
    }
}

/// `load_context(d, now)`: `None` when no request is live.
///
/// # Errors
/// `ContextError`: `context unusable: <repr>` or `context expired`.
pub(crate) fn load_context(d: &Path, now: Stamp) -> Result<Option<Context>, PyErr> {
    let f = d.join("current.json");
    if !exists(&f) {
        return Ok(None);
    }
    let parsed = (|| {
        let ctx = loads(&read_text(&f)?).map_err(|e| PyErr::json(&e))?;
        let mut vals = Vec::new();
        for k in ["request_id", "user", "channel", "space"] {
            match field(&ctx, k)? {
                PyValue::Str(s) if !s.is_empty() => vals.push(s.clone()),
                _ => return Err(PyErr::value(k)),
            }
        }
        parse_value(field(&ctx, "received")?)?;
        let exp = parse_value(field(&ctx, "expires")?)?;
        Ok((vals, exp))
    })();
    let (vals, exp) = parsed.map_err(|e| ctx_err(&e))?;
    if now.instant() >= exp.instant() {
        return Err(named("ContextError", "context expired"));
    }
    Ok(Some(Context {
        request_id: vals[0].clone(),
        user: vals[1].clone(),
        channel: vals[2].clone(),
    }))
}
