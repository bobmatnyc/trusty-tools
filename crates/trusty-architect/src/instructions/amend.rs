//! Changing a record: amend in place, supersede with a new code, reclassify as a task (#12283).
//!
//! Why: a sharpening prompt keeps the code (rev + 1); a changed direction
//! needs a new code, and only on the owner's explicit replacement words or
//! his dashboard answer, never on the Architect's inference; a record that
//! can be marked done ends as "moved to task" and stays on file.
//! What: [`amended`] (the record after an amend, not written), [`commit`],
//! [`amend`], [`supersede`] (both records in one batch) and [`reclassify`].
//! Test: `instructions_steps_match_python_goldens` (the `amend`,
//! `supersede` and `reclassify` steps).

use super::record::{
    Built, append_log, build_sources, check_class, check_schema, first_history, history_entry,
    new_doc, next_code, register, sid, usable, version,
};
use super::{
    Ctx, InstructionsError, MAX_SOURCES, R, dict, int, list, merged, num, refuse, s, text,
};
use crate::dashboard::store::py::{PyDocOut, PyStoreError};
use crate::pyjson_load::PyValue;
use crate::pystr::{py_repr, starts_with_ci, strip};
use crate::pyval::{get, py_str, truthy};

/// `REPLACEMENT.search(quote)`: instead / forget that|it|this / new direction, as words.
fn replacement(quote: &str) -> bool {
    let c: Vec<char> = quote.chars().collect();
    let words = [
        "instead",
        "forget that",
        "forget it",
        "forget this",
        "new direction",
    ];
    (0..c.len()).any(|k| {
        (k == 0 || !crate::pystr::is_word(c[k - 1]))
            && words.iter().any(|w| {
                let n = w.chars().count();
                starts_with_ci(&c[k..], w)
                    && c.get(k + n).is_none_or(|x| !crate::pystr::is_word(*x))
            })
    })
}

/// `replacement_words(old_code, srcs)`: the sids whose quote carries replacement words or names the old code.
pub(crate) fn replacement_words<'a>(
    old: &str,
    srcs: impl Iterator<Item = &'a PyValue>,
) -> Vec<String> {
    srcs.filter(|x| {
        let q = text(x, "quote");
        replacement(q) || q.contains(old)
    })
    .map(|x| py_str(&sid(x)))
    .collect()
}

/// The next free source number of a record.
pub(crate) fn first_sid(data: &PyValue) -> i64 {
    list(data, "sources")
        .iter()
        .filter_map(|x| text(x, "sid").get(1..).and_then(|n| n.parse::<i64>().ok()))
        .max()
        .unwrap_or(0)
        + 1
}

/// A record ready to write, with the history entry to log and the sources dropped past the cap.
pub(crate) struct Change {
    pub(crate) data: PyValue,
    pub(crate) log: Option<(PyValue, Vec<PyValue>)>,
}

/// `amended(...)`: the record after an in-place amend; refuses a non-active record, no
/// change, no usable new source, or a new source with replacement words.
pub(crate) fn amended(
    ctx: &Ctx,
    data: &PyValue,
    spec: &PyValue,
    old: &str,
    extra: Option<Vec<Built>>,
) -> R<Change> {
    let status = get(data, "status").map(py_str).unwrap_or_default();
    if status != "active" {
        return refuse(format!("{old} is {status}: amend an active instruction"));
    }
    let new_text = match get(spec, "text") {
        Some(t) if truthy(t) && Some(t) != get(data, "text") => t.clone(),
        _ => return refuse("amend needs a new text that differs from the current one"),
    };
    let applies = match extra {
        None => check_class(spec, get(data, "applies_when")).map(|a| Some(s(&a)))?,
        Some(_) => get(data, "applies_when").cloned(),
    };
    let rev = num(data, "rev") + 1;
    let new = match extra {
        Some(b) => b,
        None => build_sources(ctx, list(spec, "sources"), first_sid(data), rev)?,
    };
    if !new.iter().any(|b| usable(&b.src)) {
        return refuse(
            "amend needs at least one new verified or relayed owner source (the prompt that sharpened it)",
        );
    }
    let hit = replacement_words(old, new.iter().map(|b| &b.src));
    if !hit.is_empty() {
        return refuse(format!(
            "source {} uses replacement words (instead / forget that / new direction / the old code): that is a supersede, not an amend",
            hit.join(", ")
        ));
    }
    let mut srcs: Vec<PyValue> = list(data, "sources").to_vec();
    srcs.extend(new.iter().map(|b| b.src.clone()));
    let mut dropped = Vec::new();
    while srcs.len() > MAX_SOURCES {
        let i = srcs
            .iter()
            .position(|x| text(x, "role") != "origin")
            .unwrap_or(0);
        dropped.push(srcs.remove(i));
    }
    let before = get(data, "text").cloned().unwrap_or(PyValue::Null);
    let basis = new.iter().map(|b| sid(&b.src)).collect();
    let entry = history_entry(
        ctx,
        rev,
        "amend",
        (before, new_text.clone()),
        basis,
        "amend",
        get(spec, "rationale"),
        get(spec, "reason"),
        &s("Architect"),
    );
    let mut history = list(data, "history").to_vec();
    history.push(entry.clone());
    let mut patch = vec![
        ("text", new_text),
        ("rev", int(rev)),
        ("sources", PyValue::List(srcs)),
        ("updated", s(&ctx.now())),
        ("history", PyValue::List(history)),
    ];
    if let Some(a) = applies.filter(truthy) {
        patch.push(("applies_when", a));
        patch.push(("can_be_marked_done", PyValue::Bool(false)));
    }
    Ok(Change {
        data: merged(data, patch),
        log: Some((entry, dropped)),
    })
}

/// `commit(code, version, data)`: schema check, versioned update, then the log line.
pub(crate) fn commit(ctx: &Ctx, code: &str, cur: &PyDocOut, change: Change) -> R<PyValue> {
    check_schema(ctx, code, &change.data)?;
    let v = PyValue::Int(cur.version.clone());
    let r = ctx.store.update(
        &s("instructions"),
        &s(code),
        Some(&change.data),
        Some(&v),
        Some(&ctx.actor),
    )?;
    if let Some((entry, dropped)) = change.log {
        append_log(
            ctx,
            code,
            &entry,
            vec![("dropped_sources", PyValue::List(dropped))],
        )?;
    }
    Ok(version(r.version))
}

/// `amend(code, spec)`.
pub(crate) fn amend(ctx: &Ctx, code: &str, spec: &PyValue) -> R<PyValue> {
    let cur = ctx.get(code)?;
    let change = amended(ctx, &cur.data, spec, code, None)?;
    let rev = get(&change.data, "rev").cloned().unwrap_or(PyValue::Null);
    let v = commit(ctx, code, &cur, change)?;
    Ok(dict(vec![("code", s(code)), ("rev", rev), ("version", v)]))
}

/// `supersede(old_code, spec)`: the new record and the old one's end, in one batch.
pub(crate) fn supersede(ctx: &Ctx, old_code: &str, spec: &PyValue) -> R<PyValue> {
    let _lock = ctx.lock()?;
    let cur = ctx.get(old_code)?;
    let old = &cur.data;
    let status = get(old, "status").map(py_str).unwrap_or_default();
    if status != "active" {
        return refuse(format!(
            "{old_code} is {status}: only an active instruction can be superseded"
        ));
    }
    let code = next_code(ctx)?;
    let mut doc = new_doc(ctx, spec, vec![s(old_code)])?;
    let srcs = list(&doc, "sources");
    let explicit = !replacement_words(old_code, srcs.iter().filter(|x| usable(x))).is_empty();
    let answered = srcs
        .iter()
        .any(|x| get(x, "cite").map(|c| text(c, "channel")) == Some("dashboard") && usable(x));
    let basis = text(spec, "basis");
    if !((basis == "explicit" && explicit) || (basis == "answer" && answered)) {
        return refuse(format!(
            "inferred supersede refused: the new source must carry replacement words (basis explicit) or be {}'s dashboard answer (basis answer). File a D item with the draft; the old instruction stays active until he answers",
            ctx.owner
        ));
    }
    let rationale = get(spec, "rationale")
        .filter(|r| truthy(r))
        .cloned()
        .unwrap_or_else(|| s(&format!("supersedes {old_code}")));
    let class = dict(vec![
        ("call", s("supersede")),
        ("decided_by", s("Architect")),
        ("rationale", rationale),
    ]);
    let mut history = list(&doc, "history").to_vec();
    if let Some(h) = history.first_mut() {
        *h = merged(h, vec![("classification", class)]);
    }
    doc = merged(&doc, vec![("history", PyValue::List(history))]);
    let before = get(old, "text").cloned().unwrap_or(PyValue::Null);
    let reason = s(&format!("superseded by {code}"));
    let ended = history_entry(
        ctx,
        num(old, "rev"),
        "supersede",
        (before, PyValue::Null),
        Vec::new(),
        "supersede",
        get(spec, "rationale"),
        Some(&reason),
        &s("Architect"),
    );
    let mut by = list(old, "superseded_by").to_vec();
    by.push(s(&code));
    let mut old_history = list(old, "history").to_vec();
    old_history.push(ended.clone());
    let upd = vec![
        ("status", s("superseded")),
        ("superseded_by", PyValue::List(by)),
        ("updated", s(&ctx.now())),
        ("history", PyValue::List(old_history)),
    ];
    let upd_doc = dict(upd.clone());
    check_schema(ctx, &code, &doc)?;
    check_schema(ctx, old_code, &merged(old, upd))?;
    register(ctx, &code, &doc)?;
    let ops = PyValue::List(vec![
        dict(vec![
            ("op", s("set")),
            ("collection", s("instructions")),
            ("id", s(&code)),
            ("data", doc.clone()),
            ("if_version", int(0)),
        ]),
        dict(vec![
            ("op", s("update")),
            ("collection", s("instructions")),
            ("id", s(old_code)),
            ("data", upd_doc),
            ("if_version", PyValue::Int(cur.version.clone())),
        ]),
    ]);
    ctx.store.batch(&ops, Some(&ctx.actor))?;
    append_log(ctx, &code, &first_history(&doc), Vec::new())?;
    append_log(ctx, old_code, &ended, Vec::new())?;
    Ok(dict(vec![("code", s(&code)), ("superseded", s(old_code))]))
}

/// `TASK_REF_RE`: `T` or `ar-T` and two or more id characters.
fn task_ref_ok(r: &str) -> bool {
    let r = r.strip_suffix('\n').unwrap_or(r);
    let body = r.strip_prefix("ar-").unwrap_or(r);
    body.strip_prefix('T').is_some_and(|ids| {
        ids.chars().count() >= 2
            && ids
                .chars()
                .all(|c| c.is_ascii_digit() || (c.is_ascii_lowercase() && c != 'l' && c != 'o'))
    })
}

/// `reclassify(code, task_ref, note)`: end a record that is really a task as "moved to task".
pub(crate) fn reclassify(ctx: &Ctx, code: &str, task_ref: &str, note: &str) -> R<PyValue> {
    if !task_ref_ok(task_ref) {
        return refuse(format!(
            "--task-ref {} is not a task id (dashboard T.. or Architect ledger ar-T..)",
            py_repr(task_ref)
        ));
    }
    let note = strip(note);
    if note.is_empty() {
        return refuse("reclassify needs --note (why this is a task, not an instruction)");
    }
    if !task_ref.starts_with("ar-") {
        let item = match ctx.store.get(&s("items"), &s(task_ref)) {
            Ok(d) => d.data,
            Err(PyStoreError::NotFound(_)) => {
                return refuse(format!(
                    "{task_ref} is not a dashboard item; create the task first (python3 scripts/dashboard-db.py create items T ...)"
                ));
            }
            Err(e) => return Err(InstructionsError::Store(e)),
        };
        if text(&item, "kind") != "task" || !matches!(get(&item, "kind"), Some(PyValue::Str(_))) {
            let kind = get(&item, "kind").map_or_else(|| "None".to_owned(), py_str);
            return refuse(format!("{task_ref} is a {kind}, not a task"));
        }
    }
    let _lock = ctx.lock()?;
    let cur = ctx.get(code)?;
    let d = &cur.data;
    let status = get(d, "status").map(py_str).unwrap_or_default();
    if status != "active" {
        return refuse(format!(
            "{code} is {status}: only an active instruction can be reclassified"
        ));
    }
    let why = s(&format!(
        "Moved to task {task_ref}: can be marked done, so it is a task, not an instruction. {note}"
    ));
    let before = get(d, "text").cloned().unwrap_or(PyValue::Null);
    let reason = s(&format!("moved to task {task_ref}"));
    let entry = history_entry(
        ctx,
        num(d, "rev"),
        "end",
        (before, PyValue::Null),
        Vec::new(),
        "reclassify",
        Some(&why),
        Some(&reason),
        &s("Architect"),
    );
    let mut history = list(d, "history").to_vec();
    history.push(entry.clone());
    let mut by: Vec<char> = ctx.actor.to_lowercase().chars().collect();
    if let Some(c) = by.first_mut() {
        *c = c.to_uppercase().next().unwrap_or(*c);
    }
    let moved = dict(vec![
        ("task_ref", s(task_ref)),
        ("note", s(note)),
        ("at", s(&ctx.now())),
        ("by", s(&by.into_iter().collect::<String>())),
    ]);
    let upd = vec![
        ("status", s("superseded")),
        ("moved_to_task", moved),
        ("updated", s(&ctx.now())),
        ("history", PyValue::List(history)),
    ];
    check_schema(ctx, code, &merged(d, upd.clone()))?;
    let v = PyValue::Int(cur.version.clone());
    let r = ctx.store.update(
        &s("instructions"),
        &s(code),
        Some(&dict(upd)),
        Some(&v),
        Some(&ctx.actor),
    )?;
    append_log(ctx, code, &entry, Vec::new())?;
    Ok(dict(vec![
        ("code", s(code)),
        ("moved_to_task", s(task_ref)),
        ("version", version(r.version)),
    ]))
}
