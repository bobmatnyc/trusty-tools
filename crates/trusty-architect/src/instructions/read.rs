//! Reading instruction records: `show`, `digest`, `verify` and `check` (#12283).
//!
//! Why: the Architect reads the active instructions at pass start (digest),
//! and re-runs the citation checks and the record invariants each full pass
//! (check), so a vanished transcript or a broken supersede link is seen.
//! What: [`show`] (one record with its quotes and history), [`digest`] (one
//! line per active instruction, cut at a token budget), [`verify_doc`] (the
//! source checks again; a `recorded` source that cannot be located is not a
//! finding) and [`check`] (every record, plus the invariants; `--write`
//! stores changed verification states).
//! Test: `instructions_steps_match_python_goldens` (`show`, `digest`, `verify`, `check`).

use std::collections::BTreeMap;

use super::cite::parse_ts;
use super::record::sid;
use super::sources::verify;
use super::{Ctx, MAX_SOURCES, MAX_TAGS, R, dict, list, merged, num, s, text};
use crate::dashboard::store::py::to_json;
use crate::pyjson_load::PyValue;
use crate::pyval::{get, py_str, repr, truthy};

fn field(v: &PyValue, k: &str) -> String {
    get(v, k).map(py_str).unwrap_or_default()
}

fn confirmed_rev(d: &PyValue) -> Option<String> {
    get(d, "confirmed")
        .filter(|c| truthy(c))
        .map(|c| field(c, "rev"))
}

fn lapsed(ctx: &Ctx, d: &PyValue) -> bool {
    let until = get(d, "effective").map(|e| text(e, "until")).unwrap_or("");
    match (parse_ts(until), parse_ts(&ctx.now())) {
        (Some((u, _)), Some((n, _))) => u < n,
        _ => false,
    }
}

/// `digest(scope, max_tokens)`: one line per active instruction in scope (or fleet-wide).
pub(crate) fn digest(ctx: &Ctx, scope: Option<&str>, max_tokens: i64) -> R<String> {
    let mut docs = ctx.docs("instructions")?;
    docs.sort_by(|a, b| a.id.cmp(&b.id));
    let mut lines = Vec::new();
    for d in &docs {
        let x = &d.data;
        let in_scope = scope.is_none_or(
            |sc| matches!(get(x, "scope"), Some(PyValue::Str(v)) if v == sc || v == "fleet"),
        );
        if text(x, "status") != "active" || !in_scope {
            continue;
        }
        let state = confirmed_rev(x)
            .map_or_else(|| "unconfirmed".to_owned(), |r| format!("confirmed r{r}"));
        let contested = list(x, "conflicts")
            .iter()
            .any(|c| text(c, "state") == "open");
        let mut flags = String::new();
        for (f, on) in [("contested", contested), ("lapsed", lapsed(ctx, x))] {
            if on {
                flags += &format!(" {f}");
            }
        }
        let srcs = list(x, "sources");
        let newest = srcs
            .iter()
            .map(|y| {
                get(y, "cite")
                    .map(|c| text(c, "ts").chars().take(10).collect::<String>())
                    .unwrap_or_default()
            })
            .max()
            .unwrap_or_else(|| "?".into());
        lines.push(format!(
            "{}@r{} [{state}]{flags} {}: {}: {} ({} sources, newest {newest})",
            d.id,
            field(x, "rev"),
            field(x, "scope"),
            field(x, "title"),
            field(x, "text"),
            srcs.len()
        ));
    }
    let (mut out, mut used) = (Vec::new(), 0i64);
    for (i, line) in lines.iter().enumerate() {
        let cost = (line.chars().count() / 4) as i64;
        if used + cost > max_tokens {
            out.push(format!(
                "... {} more active instructions cut at {max_tokens} tokens; use `show <code>`",
                lines.len() - i
            ));
            break;
        }
        out.push(line.clone());
        used += cost;
    }
    if out.is_empty() {
        return Ok(format!(
            "no active instructions{}",
            scope.map(|sc| format!(" in {sc}")).unwrap_or_default()
        ));
    }
    Ok(out.join("\n"))
}

/// `show(code)`: the record with its quotes, history and links.
pub(crate) fn show(ctx: &Ctx, code: &str) -> R<String> {
    let d = ctx.get(code)?.data;
    let conf =
        confirmed_rev(&d).map_or_else(|| "unconfirmed".to_owned(), |r| format!("confirmed r{r}"));
    let rev = field(&d, "rev");
    let mut o = vec![
        format!(
            "{code}@r{rev} {} ({conf}) scope {} kind {}",
            field(&d, "status"),
            field(&d, "scope"),
            field(&d, "kind")
        ),
        field(&d, "title"),
        format!(
            "Instruction (Architect's wording, rev {rev}): {}",
            field(&d, "text")
        ),
        format!("Sources ({}'s words):", ctx.owner),
    ];
    for x in list(&d, "sources") {
        let v = get(x, "verified").cloned().unwrap_or(PyValue::Null);
        let step = get(&v, "step")
            .filter(|st| truthy(st))
            .map(|st| format!(" {}", py_str(st)))
            .unwrap_or_default();
        let trust = get(x, "trust").map_or_else(|| "direct".to_owned(), py_str);
        let cite = get(x, "cite").cloned().unwrap_or(PyValue::Null);
        o.push(format!(
            "  {} {} {} {} [{}{step}; {trust}]",
            field(x, "sid"),
            field(x, "role"),
            field(&cite, "ref"),
            field(&cite, "ts"),
            field(&v, "state")
        ));
        o.push(format!("      \"{}\"", field(x, "quote")));
    }
    o.push("History:".into());
    for h in list(&d, "history") {
        let why = match get(h, "reason").filter(|r| truthy(r)) {
            Some(r) => py_str(r),
            None => get(h, "classification")
                .filter(|c| truthy(c))
                .map(|c| field(c, "rationale"))
                .unwrap_or_default(),
        };
        o.push(format!(
            "  r{} {} {} by {}: {why}",
            field(h, "rev"),
            field(h, "at"),
            field(h, "change"),
            field(h, "by")
        ));
    }
    if let Some(m) = get(&d, "moved_to_task").filter(|m| truthy(m)) {
        o.push(format!(
            "Moved to task {} ({}): {}",
            field(m, "task_ref"),
            field(m, "at"),
            field(m, "note")
        ));
    }
    if let Some(a) = get(&d, "applies_when").filter(|a| truthy(a)) {
        o.push(format!("Applies when: {}", py_str(a)));
    }
    let (sup, by) = (get(&d, "supersedes"), get(&d, "superseded_by"));
    if sup.is_some_and(truthy) || by.is_some_and(truthy) {
        let r = |v: Option<&PyValue>| v.map_or_else(|| "None".to_owned(), repr);
        o.push(format!("Supersedes {}; superseded by {}", r(sup), r(by)));
    }
    for n in list(&d, "architect_notes") {
        o.push(format!(
            "Architect note {}: {}",
            field(n, "at"),
            field(n, "text")
        ));
    }
    Ok(o.join("\n"))
}

/// `verify_doc(code, data)`: (findings, the sources with fresh verification states).
pub(crate) fn verify_doc(ctx: &Ctx, code: &str, data: &PyValue) -> (Vec<String>, Vec<PyValue>) {
    let (mut finds, mut new) = (Vec::new(), Vec::new());
    for x in list(data, "sources") {
        let prev = get(x, "verified").map(|v| text(v, "state"));
        let v = verify(ctx, x, prev);
        let kept = ["state", "at", "by", "step"]
            .into_iter()
            .filter_map(|k| get(&v, k).map(|y| (k, y.clone())))
            .collect();
        new.push(merged(x, vec![("verified", dict(kept))]));
        let state = text(&v, "state");
        let step = get(&v, "step").map_or_else(|| "None".to_owned(), py_str);
        let excused = text(x, "trust") == "recorded" && step == "locate";
        if matches!(state, "unverified" | "unavailable") && !excused {
            finds.push(format!(
                "{code} {} {state} ({step}): {}",
                py_str(&sid(x)),
                field(&v, "why")
            ));
        }
    }
    (finds, new)
}

fn codes(v: &PyValue, k: &str) -> Vec<String> {
    list(v, k).iter().map(py_str).collect()
}

/// `invariants(code, data, others)`: supersede links, confirmation, source ids, tags, schema.
fn invariants(
    ctx: &Ctx,
    code: &str,
    data: &PyValue,
    others: &BTreeMap<String, PyValue>,
) -> R<Vec<String>> {
    let mut f = Vec::new();
    let (status, by) = (text(data, "status"), list(data, "superseded_by"));
    let ended = ["ended_by", "moved_to_task"]
        .iter()
        .any(|k| get(data, k).is_some_and(truthy));
    if status == "superseded" && by.is_empty() && !ended {
        f.push(format!(
            "{code} superseded with no successor and no ended_by"
        ));
    }
    if status == "active" && !by.is_empty() {
        f.push(format!(
            "{code} is active but lists superseded_by {}",
            repr(&PyValue::List(by.to_vec()))
        ));
    }
    for (key, back, name) in [
        ("supersedes", "superseded_by", "supersedes"),
        ("superseded_by", "supersedes", "superseded_by"),
    ] {
        for o in codes(data, key) {
            match others.get(&o) {
                None => f.push(format!("{code} {name} {o}, which is not in the store")),
                Some(other) if !codes(other, back).contains(&code.to_owned()) => {
                    f.push(format!(
                        "{code} {name} {o} but {o} does not list it in {back}"
                    ));
                }
                Some(_) => {}
            }
        }
    }
    if let Some(c) = get(data, "confirmed").filter(|c| truthy(c))
        && num(c, "rev") > num(data, "rev")
    {
        f.push(format!(
            "{code} confirmed rev {} is newer than rev {}",
            field(c, "rev"),
            field(data, "rev")
        ));
    }
    let sids: Vec<String> = list(data, "sources")
        .iter()
        .map(|x| py_str(&sid(x)))
        .collect();
    let unique: std::collections::BTreeSet<_> = sids.iter().collect();
    if unique.len() != sids.len() || sids.len() > MAX_SOURCES {
        f.push(format!(
            "{code} has duplicate source ids or more than {MAX_SOURCES} sources"
        ));
    }
    if list(data, "tags").len() > MAX_TAGS {
        f.push(format!("{code} has more than {MAX_TAGS} tags"));
    }
    let errs = crate::dashboard::schema_check::script::validate(
        &ctx.schema_dir,
        "instructions",
        code,
        &to_json(data),
    )
    .map_err(|e| {
        super::InstructionsError::Store(crate::dashboard::store::py::PyStoreError::Schema(
            e.to_string(),
        ))
    })?;
    f.extend(errs.into_iter().map(|e| format!("{code} schema: {e}")));
    Ok(f)
}

/// `check(write)`: every record's findings; with `write`, changed verification states are stored.
pub(crate) fn check(ctx: &Ctx, write: bool) -> R<Vec<String>> {
    let docs = ctx.docs("instructions")?;
    let others: BTreeMap<String, PyValue> = docs
        .iter()
        .map(|d| (d.id.clone(), d.data.clone()))
        .collect();
    let mut finds = Vec::new();
    for d in &docs {
        let (fs, new) = verify_doc(ctx, &d.id, &d.data);
        finds.extend(fs);
        finds.extend(invariants(ctx, &d.id, &d.data, &others)?);
        let state = |x: &PyValue| get(x, "verified").map(|v| text(v, "state").to_owned());
        let changed = list(&d.data, "sources")
            .iter()
            .zip(&new)
            .any(|(a, b)| state(a) != state(b));
        if write && changed {
            let patch = dict(vec![("sources", PyValue::List(new))]);
            let v = PyValue::Int(d.version.clone());
            ctx.store.update(
                &s("instructions"),
                &s(&d.id),
                Some(&patch),
                Some(&v),
                Some(&ctx.actor),
            )?;
        }
    }
    Ok(finds)
}
