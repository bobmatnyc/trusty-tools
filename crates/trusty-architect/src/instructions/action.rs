//! The owner's page clicks on an instruction card: confirm, correct, convert to ADR; and ADR links (#12283).
//!
//! Why: the page writes `owner_action` with status `new`; only this command
//! applies it, the same pass, so the record and its history say what the
//! owner did and when.
//! What: [`apply_action`] applies `confirm` (sets `confirmed` to the revision
//! the owner saw), `correct` (amends with his words as a dashboard source,
//! or records the reply) and `adr` (a draft ADR, linked in `adrs`; the file
//! is removed again when the record write fails); [`adr_link`] links an
//! existing ADR file.
//! Test: `instructions_steps_match_python_goldens` (the `apply-action` and `adr-link` steps).

use super::adr::{self, Converted};
use super::amend::{Change, amended, commit, first_sid};
use super::record::{append_log, build_sources, check_schema, history_entry, version};
use super::{Ctx, R, dict, list, merged, num, refuse, s, text};
use crate::dashboard::store::py::PyDocOut;
use crate::pyjson_load::PyValue;
use crate::pyval::{get, py_str, truthy};

fn adr_history(ctx: &Ctx, data: &PyValue, rationale: String) -> PyValue {
    let r = PyValue::Str(rationale);
    history_entry(
        ctx,
        num(data, "rev"),
        "adr",
        (PyValue::Null, PyValue::Null),
        Vec::new(),
        "adr",
        Some(&r),
        None,
        &s("Architect"),
    )
}

/// `commit_adr(...)`: the record update (adrs + history), then the INDEX row and the log line.
fn commit_adr(
    ctx: &Ctx,
    code: &str,
    cur: &PyDocOut,
    patch: Vec<(&str, PyValue)>,
    hist: PyValue,
    draft: Option<&Converted>,
) -> R<PyValue> {
    let data = &cur.data;
    let mut history = list(data, "history").to_vec();
    history.push(hist.clone());
    let mut all = vec![
        ("updated", s(&ctx.now())),
        ("history", PyValue::List(history)),
    ];
    all.extend(patch);
    let out = merged(data, all);
    let written = check_schema(ctx, code, &out).and_then(|()| {
        let v = PyValue::Int(cur.version.clone());
        Ok(ctx.store.update(
            &s("instructions"),
            &s(code),
            Some(&out),
            Some(&v),
            Some(&ctx.actor),
        )?)
    });
    let r = match written {
        Ok(r) => r,
        Err(e) => {
            if let Some(d) = draft {
                // #12283: a failed removal is logged; the write error still returns.
                adr::discard(std::path::Path::new(&d.path));
            }
            return Err(e);
        }
    };
    if let Some(d) = draft {
        adr::write_index(&d.index)?;
    }
    append_log(ctx, code, &hist, Vec::new())?;
    Ok(version(r.version))
}

/// The `adrs` list with `entry` appended.
fn with_adr(data: &PyValue, entry: &PyValue) -> PyValue {
    let mut adrs = list(data, "adrs").to_vec();
    adrs.push(entry.clone());
    PyValue::List(adrs)
}

/// `apply_action(code, text, reply)`: apply the owner's new page click and mark it applied.
pub(crate) fn apply_action(
    ctx: &Ctx,
    code: &str,
    new_text: Option<&str>,
    reply: Option<&str>,
) -> R<PyValue> {
    let cur = ctx.get(code)?;
    let data = &cur.data;
    let act = match get(data, "owner_action") {
        Some(a) if truthy(a) && text(a, "status") == "new" => a.clone(),
        _ => return refuse(format!("{code} has no new owner action")),
    };
    let t = ctx.now();
    let reply = reply.filter(|r| !r.is_empty());
    let mut patch = vec![("status", s("applied")), ("applied_at", s(&t))];
    if let Some(r) = reply {
        patch.push(("reply", s(r)));
    }
    let done = merged(&act, patch);
    let kind = text(&act, "type");
    let field = |v: &PyValue, k: &str| get(v, k).cloned().unwrap_or(PyValue::Null);
    if kind == "adr" {
        return apply_adr(ctx, code, &cur, done);
    }
    let change = if kind == "confirm" {
        let rev = field(data, "rev");
        let seen = get(&act, "rev")
            .filter(|r| truthy(r))
            .cloned()
            .unwrap_or_else(|| rev.clone());
        let mut why = format!("{} confirmed r{} on the page", ctx.owner, py_str(&seen));
        if seen != rev {
            why += &format!("; the record is now r{}", py_str(&rev));
        }
        let why = PyValue::Str(why);
        let entry = history_entry(
            ctx,
            num(data, "rev"),
            "confirm",
            (PyValue::Null, PyValue::Null),
            Vec::new(),
            "confirm",
            Some(&why),
            None,
            &field(&act, "by"),
        );
        let mut history = list(data, "history").to_vec();
        history.push(entry.clone());
        let confirmed = dict(vec![
            ("rev", seen),
            ("by", field(&act, "by")),
            ("at", field(&act, "at")),
        ]);
        let out = merged(
            data,
            vec![
                ("confirmed", confirmed),
                ("owner_action", done),
                ("updated", s(&t)),
                ("history", PyValue::List(history)),
            ],
        );
        Change {
            data: out,
            log: Some((entry, Vec::new())),
        }
    } else if let Some(wording) = new_text.filter(|w| !w.is_empty()) {
        let at = text(&act, "at");
        let src = dict(vec![
            (
                "cite",
                dict(vec![
                    ("channel", s("dashboard")),
                    ("ref", s(&format!("dash:{code}@{at}"))),
                    ("ts", field(&act, "at")),
                ]),
            ),
            ("quote", get(&act, "text").cloned().unwrap_or_else(|| s(""))),
            ("role", s("sharpens")),
        ]);
        let new = build_sources(ctx, &[src], first_sid(data), num(data, "rev") + 1)?;
        let mut spec = vec![
            ("text", s(wording)),
            (
                "rationale",
                s(&format!("{} corrected the wording on the page", ctx.owner)),
            ),
        ];
        spec.push(("reason", reply.map_or(PyValue::Null, s)));
        let mut change = amended(ctx, data, &dict(spec), code, Some(new))?;
        change.data = merged(&change.data, vec![("owner_action", done)]);
        change
    } else {
        if reply.is_none() {
            return refuse(
                "a correct action needs --text (the new wording) or --reply (how it was handled)",
            );
        }
        Change {
            data: merged(data, vec![("owner_action", done), ("updated", s(&t))]),
            log: None,
        }
    };
    let v = commit(ctx, code, &cur, change)?;
    let line = dict(vec![
        ("at", s(&t)),
        ("change", s("owner_action")),
        ("action", act.clone()),
    ]);
    append_log(ctx, code, &line, vec![("applied", PyValue::Bool(true))])?;
    Ok(dict(vec![
        ("code", s(code)),
        ("applied", field(&act, "type")),
        ("version", v),
    ]))
}

/// `apply_adr(...)`: a draft (Proposed) ADR from the instruction, linked on the record.
fn apply_adr(ctx: &Ctx, code: &str, cur: &PyDocOut, done: PyValue) -> R<PyValue> {
    let data = &cur.data;
    let applied_at = text(&done, "applied_at").to_owned();
    let draft = adr::convert(ctx, code, data, text(&done, "project"), &applied_at)?;
    let e = &draft.entry;
    let why = format!(
        "{} asked to convert {code} to an ADR; drafted {}:{} as Proposed",
        ctx.owner,
        text(e, "project"),
        text(e, "path")
    );
    let hist = adr_history(ctx, data, why);
    let patch = vec![("adrs", with_adr(data, e)), ("owner_action", done)];
    let v = commit_adr(ctx, code, cur, patch, hist, Some(&draft))?;
    let action = get(data, "owner_action").cloned().unwrap_or(PyValue::Null);
    let line = dict(vec![
        ("at", s(&applied_at)),
        ("change", s("owner_action")),
        ("action", action),
    ]);
    append_log(ctx, code, &line, vec![("applied", PyValue::Bool(true))])?;
    Ok(dict(vec![
        ("code", s(code)),
        ("applied", s("adr")),
        ("adr", draft.entry.clone()),
        ("version", v),
    ]))
}

/// `adr_link(code, path, project)`: link an existing ADR file to the record.
pub(crate) fn adr_link(ctx: &Ctx, code: &str, path: &str, project: &str) -> R<PyValue> {
    let cur = ctx.get(code)?;
    let entry = adr::link(ctx, path, project, &ctx.now())?;
    let (p, at) = (text(&entry, "project"), text(&entry, "path"));
    if list(&cur.data, "adrs")
        .iter()
        .any(|a| text(a, "path") == at && text(a, "project") == p)
    {
        return refuse(format!("{p}:{at} is already linked to {code}"));
    }
    let why = format!(
        "Linked existing ADR {:04} ({p}:{at})",
        num(&entry, "number")
    );
    let hist = adr_history(ctx, &cur.data, why);
    let v = commit_adr(
        ctx,
        code,
        &cur,
        vec![("adrs", with_adr(&cur.data, &entry))],
        hist,
        None,
    )?;
    Ok(dict(vec![
        ("code", s(code)),
        ("adr", entry),
        ("version", v),
    ]))
}
