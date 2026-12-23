//! `ilio apply`, the ledger part: an IL block to one batch of ops.
//!
//! Why: the model ends a turn with a block; one commit must record its session
//! `next`, task note and progress, `close:` ids, `act:` lines, reminders and
//! `new:` items, or none of it. The Architect ruled that Rust owns the ledger files
//! only: the dashboard store, the steering log and `last-apply.json` stay in
//! Python, which can call `datg batch` with the ops this builds.
//! What: [`plan`] builds the ops from the block and a snapshot of the state, and
//! collects each line it refuses as a [`Problem`] (#12294);
//! [`apply_block`] runs them through [`crate::il::Ledger::write_ops`]. A `new:`
//! D or A needs a dashboard item first, so it is refused unless `no_dashboard`
//! says to write the ledger item alone.
//! Test: `golden_steps_match_python_byte_for_byte` (apply, pct-unchanged and missing-done_when steps),
//! `apply_new_decision_and_action_need_the_dashboard_flag`, `apply_blocks_write_the_same_ledger_as_python`,
//! `apply_matches_python_on_more_blocks`.

use super::newline::{lists_lettered_choices, parse_d_opts, parse_new, parse_subs, sentence_count};
use super::{parent_goal, parse_block, task_id};
use crate::il::Ledger;
use crate::il::error::{IlError, IlResult, invalid};
use crate::il::json::{Json, obj};
use crate::il::limits::TITLE_MAX;
use crate::il::ops::{Ctx, Ev};
use crate::il::time::fmt_sec;
use crate::pystr::{py_repr, strip};

fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn get<'a>(rows: &'a [(String, String)], k: &str) -> &'a str {
    rows.iter()
        .rev()
        .find(|(n, _)| n == k)
        .map_or("", |(_, v)| v.as_str())
}

fn or_null(s: &str) -> Json {
    if s.is_empty() { Json::Null } else { s.into() }
}

fn act_op(raw: &str, rows: &[(String, String)], goal: &str, who: &str) -> IlResult<Json> {
    let mut parts = raw.split(" | ").map(|x| strip(x).to_owned());
    let what = parts.next().unwrap_or_default();
    let mut kv: Vec<(String, String)> = Vec::new();
    for x in parts {
        let known = x
            .split_once(':')
            .filter(|(k, _)| matches!(strip(k), "owner" | "ev" | "goal" | "refs"));
        let Some((k, v)) = known else {
            return invalid(format!(
                "act: unknown part {}; use | owner: | ev: | goal: | refs:",
                py_repr(&cut(&x, 40))
            ));
        };
        let v = strip(v).trim_matches('"').to_owned();
        kv.retain(|(n, _)| n != strip(k));
        kv.push((strip(k).to_owned(), v));
    }
    let pick = |k: &str| {
        kv.iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    Ok(obj([
        ("op", "act".into()),
        ("who", who.into()),
        ("what", what.into()),
        ("owner_words", pick("owner").unwrap_or_default().into()),
        (
            "evidence",
            pick("ev")
                .unwrap_or_else(|| get(rows, "evidence").to_owned())
                .into(),
        ),
        (
            "goal",
            pick("goal").unwrap_or_else(|| goal.to_owned()).into(),
        ),
        (
            "refs",
            pick("refs")
                .unwrap_or_else(|| get(rows, "refs").to_owned())
                .into(),
        ),
    ]))
}

fn new_op(
    raw: &str,
    st: &Json,
    rows: &[(String, String)],
    made: &[Json],
) -> IlResult<Option<Json>> {
    // #12294: the form names the detail escapes and the fenced-command rule (2b2096bf06).
    let form = || {
        invalid(format!(
            "new: not in the form K \"title\" [goal G] [session=S] [brief=P] [task=T] [multistep] [done_when=\"acceptance criteria, T requires it\"] [detail=\"plain context, D needs 120+ chars; a backslash-n is a newline, ~~~ a code fence; a command goes alone in a fence\"] [subs=\"k: question [:: detail] [rec=yes|no] || k2: ...\" (D only)] [opts \"Label :: sentences\"*|\"Label :: sentences\" (D; A may use `opts done*`)]: {}",
            cut(raw, 80)
        ))
    };
    let Some(m) = parse_new(raw) else {
        return form();
    };
    let tlen = m.title.chars().count();
    if tlen > TITLE_MAX {
        return invalid(format!(
            "new: title is {tlen} chars, over {TITLE_MAX}: {}...",
            cut(&m.title, 60)
        ));
    }
    // #12294: in a one-line `new:`, a backslash-n in detail is a newline and ~~~ a code fence (2b2096bf06).
    let detail = m
        .detail
        .as_deref()
        .map(|d| d.replace("\\n", "\n").replace("~~~", "```"));
    let dtl = strip(detail.as_deref().unwrap_or("")).to_owned();
    let head = cut(raw, 60);
    if m.kind == 'D' && (dtl.chars().count() < 120 || sentence_count(&dtl) < 3) {
        return invalid(format!(
            "new: D needs detail=\"...\" of at least 120 characters and 3 sentences, one paragraph in plain language; load architect-writing-style: {head}"
        ));
    }
    let goal = m
        .goal
        .clone()
        .unwrap_or_else(|| parent_goal(st, get(rows, "task")));
    let mut op = obj([
        ("op", "add".into()),
        ("kind", m.kind.to_string().into()),
        ("title", m.title.as_str().into()),
        ("goal", goal.into()),
    ]);
    match (&m.done_when, m.kind) {
        (Some(w), _) => op.set("done_when", w.as_str()),
        (None, 'T') => {
            return invalid(format!(
                "new: T needs done_when=\"acceptance criteria\" (one line, `;`-separated): {head}"
            ));
        }
        _ => {}
    }
    if m.toks.iter().any(|t| t == "multistep") {
        op.set("multistep", true);
    }
    if let Some(d) = &detail {
        op.set("detail", d.as_str());
    }
    if let Some(s) = &m.subs {
        if m.kind != 'D' {
            return invalid(format!("new: subs= is for D only: {head}"));
        }
        op.set("subs", parse_subs(s)?);
    }
    if m.kind == 'D' && lists_lettered_choices(&dtl) {
        return invalid(format!(
            "new: D detail lists lettered choices (Option a/b); move the choices into opts \"Label :: sentences\"*|\"Label :: sentences\": {head}"
        ));
    }
    if let Some(o) = &m.opts {
        let opts = if m.kind == 'D' {
            parse_d_opts(o, raw)?
        } else {
            plain_opts(&o.split('|').collect::<Vec<_>>().join(","))
        };
        op.set("opts", opts);
    }
    let kind_name = match m.kind {
        'D' => Some("question"),
        'A' => Some("action"),
        _ => None,
    };
    let dup = st.arr("items").iter().any(|i| {
        Some(i.s("kind")) == kind_name && i.s("status") == "open" && i.s("title") == m.title
    }) || (m.kind == 'T'
        && st
            .arr("tasks")
            .iter()
            .any(|t| t.s("title") == m.title && t.s("status") != "done"))
        || made
            .iter()
            .any(|o| o.s("title") == m.title && o.s("kind") == m.kind.to_string());
    Ok((!dup).then_some(op))
}

/// `datg._opts`: `"a*,b"` to `[{l, rec}]`.
fn plain_opts(s: &str) -> Json {
    Json::Arr(
        s.split(',')
            .map(|p| strip(p).to_owned())
            .filter(|p| !p.is_empty())
            .map(|p| {
                obj([
                    ("l", p.trim_end_matches('*').into()),
                    ("rec", p.ends_with('*').into()),
                ])
            })
            .collect(),
    )
}

/// One planning refusal: `(code, field label, detail)`, as `ilio.py` `_problem` returns it.
pub type Problem = (String, String, String);

/// datg field name -> the block field it came from (`NAME_FIELD`).
fn name_field(name: &str) -> Option<&'static str> {
    match name {
        "remaining" => Some("remaining"),
        "est" => Some("est"),
        "progress_note" => Some("done"),
        "pulse" => Some("decided"),
        _ => None,
    }
}

/// `LIM_MSG`: `<name> must be .*<= <cap> chars.*(got <got>)` as `(name, cap, got)`.
fn lim_msg(msg: &str) -> Option<(&str, &str, &str)> {
    let (name, rest) = msg.split_once(" must be ")?;
    let ok_name = !name.is_empty()
        && name
            .chars()
            .all(|c| c == '.' || c == ' ' || c == '_' || c.is_alphanumeric());
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    // `\(got (\d+)\)`: the last one, as the greedy `.*` before it finds.
    let (at, got) = rest.rmatch_indices("(got ").find_map(|(i, _)| {
        let (n, _) = rest[i + 5..].split_once(')')?;
        digits(n).then_some((i, n))
    })?;
    // `<= (\d+) chars`: the last one before it, as the greedy `.*` finds.
    let cap = rest[..at].rmatch_indices("<= ").find_map(|(i, _)| {
        let tail = &rest[i + 3..at];
        let n = tail
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(tail.len());
        (n > 0 && tail[n..].starts_with(" chars")).then(|| &tail[..n])
    })?;
    ok_name.then_some((name, cap, got))
}

/// Why: `ilio.py` names the code and the block line of a refused line so the
/// model can fix that line (#12294, freeze 2b2096bf06).
/// What: `_problem`: a datg length refusal (`LIM_MSG`) is `LONG <field>: <got> > <cap>`,
/// the field being the `act`/`new` label or the block field the datg name came from,
/// plus ` (<name>)` when they differ (#13005); `session record would be N B (> M B limit)`
/// is `SESSION <label>: N > M bytes`; a title over its cap is `LONG`; an `opts: `
/// message is `OPTS`; a command outside a copy block on a `new:` line gains the escape
/// hint; anything else is `APPLY`.
/// Test: `a_length_refusal_is_classed_long`, `check_matches_python_on_more_blocks`
/// (`new_title_too_long`, `act_unknown_part`), `problem_classes_session_and_length_refusals`.
pub(super) fn problem(lab: &str, msg: &str) -> Problem {
    if let Some((name, cap, got)) = lim_msg(msg) {
        let lab = if lab.starts_with("act") || lab.starts_with("new") {
            lab.to_owned()
        } else {
            name_field(name).map_or_else(|| lab.to_owned(), str::to_owned)
        };
        let base = lab.split('[').next().unwrap_or("");
        let extra = if name.starts_with(base) || name_field(name) == Some(base) {
            String::new()
        } else {
            format!(" ({name})")
        };
        return ("LONG".into(), lab, format!("{got} > {cap}{extra}"));
    }
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if let Some((got, tail)) = msg
        .strip_prefix("session record would be ")
        .and_then(|r| r.split_once(" B (> "))
        && let Some((cap, _)) = tail.split_once(" B limit)")
        && digits(got)
        && digits(cap)
    {
        return ("SESSION".into(), lab.into(), format!("{got} > {cap} bytes"));
    }
    if let Some((got, tail)) = msg
        .strip_prefix("new: title is ")
        .and_then(|r| r.split_once(" chars, over "))
    {
        let cap: String = tail.chars().take_while(char::is_ascii_digit).collect();
        if digits(got) && !cap.is_empty() {
            return ("LONG".into(), lab.into(), format!("{got} > {cap}"));
        }
    }
    let mut msg = msg.to_owned();
    if msg.contains("outside a copy block") && lab.starts_with("new") {
        msg.push_str("; in a new: line ~~~ is a fence, backslash-n a newline");
    }
    if let Some(rest) = msg.strip_prefix("opts: ") {
        return ("OPTS".into(), lab.into(), rest.to_owned());
    }
    ("APPLY".into(), lab.into(), msg)
}

/// `f"IL-REJECT {c} {lab}: {d}"[:240]`: the reject line `check` and `apply` print for a problem.
pub fn problem_line((code, lab, detail): &Problem) -> String {
    cut(&format!("IL-REJECT {code} {lab}: {detail}"), 240)
}

/// `act`, or `act[n]` when the block has more than one line of kind `k`.
fn label(k: &str, n: usize, count: usize) -> String {
    if count > 1 {
        format!("{k}[{n}]")
    } else {
        k.to_owned()
    }
}

/// `str(t0.get("remaining") or "").strip()` is empty: no stored remaining.
fn no_stored_remaining(t: &Json) -> bool {
    match t.get("remaining") {
        Some(v) if v.truthy() => matches!(v, Json::Str(s) if strip(s).is_empty()),
        _ => true,
    }
}

/// What `apply` decided to write.
pub struct Plan {
    /// The ops, in `ilio.py`'s order.
    pub ops: Vec<Json>,
    /// #13005: the block line each op came from (`plan_block`'s `(label, op)`), one per op.
    pub labels: Vec<String>,
    /// #12294: every line `apply` refuses, in `plan_block` order; none written when any.
    pub problems: Vec<Problem>,
}

/// Why: `apply` writes all of a block or none of it, and `check` reports what
/// `apply` would refuse, one line per bad block line (`plan_block`, 2b2096bf06).
/// What: the ops for `text` against a snapshot `st`, plus each planning
/// [`Problem`]: `PCT-STALE` for an unchanged `pct` with progress in `done:` and no
/// `remaining` in the block or stored on the task, and one per bad `act:`/`new:`.
/// Test: `apply_matches_python_on_more_blocks`, `check_matches_python_on_more_blocks`.
///
/// # Errors
/// `Invalid` for a D/A without `no_dashboard`; other `IlError`s from the line parsers.
pub fn plan(text: &str, st: &Json, who: &str, now: i64, no_dashboard: bool) -> IlResult<Plan> {
    let parsed = parse_block(text).unwrap_or_default();
    let rows = &parsed[..];
    let mut ops = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    let mut problems: Vec<Problem> = Vec::new();
    // #13005: each op keeps the label of its block line, for the dry run's problems.
    let mut push = |ops: &mut Vec<Json>, lab: &str, op: Json| {
        labels.push(lab.to_owned());
        ops.push(op);
    };
    if !get(rows, "next").is_empty() {
        push(
            &mut ops,
            "next",
            obj([
                ("op", "session".into()),
                // #12502: stored whole; datg bounds `next` at 400.
                ("next", get(rows, "next").into()),
            ]),
        );
    }
    let tid = task_id(st, get(rows, "task"));
    // #12502: the note is stored whole; datg bounds the pulse at PULSE_MAX (820).
    let note: String = ["decided", "delta"]
        .iter()
        .filter(|k| !get(rows, k).is_empty())
        .map(|k| format!("{k}: {}", get(rows, k)))
        .collect::<Vec<_>>()
        .join("; ");
    if let Some(tid) = &tid
        && !note.is_empty()
    {
        push(
            &mut ops,
            "decided",
            obj([
                ("op", "pulse".into()),
                ("id", tid.as_str().into()),
                ("note", note.into()),
            ]),
        );
    }
    let pct = get(rows, "pct");
    let pct_chars: Vec<char> = pct.chars().collect();
    if let Some(tid) = &tid
        && let Some(n) = (!pct.is_empty())
            .then(|| crate::pystr::parse_digits(&pct_chars))
            .flatten()
    {
        let t0 = st.arr("tasks").iter().find(|t| t.s("id") == *tid);
        let done = strip(get(rows, "done")).to_lowercase();
        // #12294: a stored remaining still holds, so PCT-STALE needs none there either (R17, 2b2096bf06).
        if t0.and_then(|t| t.i("pct")) == i64::try_from(n).ok()
            && !matches!(done.as_str(), "" | "none" | "nothing" | "-")
            && strip(get(rows, "remaining")).is_empty()
            && t0.is_none_or(no_stored_remaining)
        {
            problems.push((
                "PCT-STALE".into(),
                "pct".into(),
                format!(
                    "pct {pct} is unchanged for {tid} but done: claims progress; move pct or give remaining:"
                ),
            ));
        }
        push(
            &mut ops,
            "pct",
            obj([
                ("op", "pulse".into()),
                ("id", tid.as_str().into()),
                // #13005: over 100 is None here (check_all's PCT line reports it); the value is
                // `int(pct)`'s digits, so a non-ASCII digit passes datg's pulse as in Python.
                (
                    "pct",
                    if n <= 100 {
                        n.to_string().into()
                    } else {
                        Json::Null
                    },
                ),
                // #12502: stored whole; datg bounds `progress_note` at 400.
                ("progress_note", get(rows, "done").into()),
                ("est", or_null(get(rows, "est"))),
                ("remaining", or_null(get(rows, "remaining"))),
                ("progress_at", fmt_sec(now).into()),
            ]),
        );
    }
    let live_ids: Vec<String> = crate::il::ilio::ledger_ids(st)
        .into_iter()
        .filter(|(_, _, s, _)| s != "done")
        .map(|(i, ..)| i)
        .collect();
    for tok in get(rows, "close")
        .split([' ', ','])
        .filter(|t| !t.is_empty())
    {
        if let Some(full) = super::full_id_of(tok)
            && live_ids.contains(&full)
        {
            let outcome = [get(rows, "evidence"), get(rows, "done")]
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap_or("closed");
            push(
                &mut ops,
                "close",
                obj([
                    ("op", "close".into()),
                    ("id", full.into()),
                    // #12502: stored whole; datg bounds `outcome` at 400.
                    ("outcome", outcome.into()),
                ]),
            );
        }
    }
    let goal = parent_goal(st, get(rows, "task"));
    let count = |kind: &str| rows.iter().filter(|(k, _)| k == kind).count();
    let (n_act, n_new) = (count("act"), count("new"));
    // #12294: a bad act:/new: line is a problem on its own label; every line is still planned (2b2096bf06).
    let mut seen = 0;
    for (k, v) in rows {
        if k == "act" {
            seen += 1;
            let lab = label("act", seen, n_act);
            match act_op(v, rows, &goal, who) {
                Ok(op) => push(&mut ops, &lab, op),
                Err(IlError::Invalid(m)) => problems.push(problem(&lab, &m)),
                Err(e) => return Err(e),
            }
        }
    }
    for (k, v) in rows {
        // #13005: a bad reminder is check_all's REMIND line, never an op (`not remind_problem(v, st)`).
        if k == "remind"
            && let Some(m) = super::check::parse_remind(v)
            && super::check::remind_problem(v, st).is_none()
        {
            push(
                &mut ops,
                "remind",
                obj([
                    ("op", "remind".into()),
                    ("id", task_id(st, &m.task).map_or(Json::Null, Json::from)),
                    ("at", m.at.as_str().into()),
                    ("every", m.every.as_deref().map_or(Json::Null, Json::from)),
                    ("note", m.note.as_str().into()),
                ]),
            );
        }
    }
    let mut items: Vec<Json> = Vec::new();
    let mut item_labels: Vec<String> = Vec::new();
    seen = 0;
    for (k, raw) in rows {
        if k != "new" {
            continue;
        }
        seen += 1;
        let lab = label("new", seen, n_new);
        match new_op(raw, st, rows, &items) {
            Ok(Some(op)) => {
                items.push(op);
                item_labels.push(lab);
            }
            Ok(None) => {}
            Err(IlError::Invalid(m)) => problems.push(problem(&lab, &m)),
            Err(e) => return Err(e),
        }
    }
    if !no_dashboard && items.iter().any(|o| matches!(o.s("kind"), "D" | "A")) {
        return invalid(
            "new: D|A needs a dashboard item first (dashboard-db.py stays in Python); pass --no-dashboard to write the ledger item alone",
        );
    }
    ops.extend(items);
    labels.extend(item_labels);
    Ok(Plan {
        ops,
        labels,
        problems,
    })
}

/// `apply_block`: plans and writes; returns the summary line and the events the write logged
/// (#12294: `ilio.apply_block` hands them to `datg.close_on_dashboard`).
///
/// # Errors
/// Planning refusals (the problems' details joined by `; `, as `str(Rejected)`) and every `write_ops` failure.
pub fn apply_block(
    ledger: &Ledger,
    ctx: &mut Ctx,
    text: &str,
    who: &str,
    no_dashboard: bool,
) -> IlResult<(String, Vec<Ev>)> {
    let st = ledger.load_for_write()?;
    let plan = plan(text, &st, who, ctx.epoch(), no_dashboard)?;
    if !plan.problems.is_empty() {
        // #12294: `Rejected`; the CLI prints the lines from `plan` on the read snapshot first.
        let details: Vec<&str> = plan.problems.iter().map(|(_, _, d)| d.as_str()).collect();
        return invalid(details.join("; "));
    }
    if plan.ops.is_empty() {
        return Ok(("nothing to write".to_owned(), Vec::new()));
    }
    let n = plan.ops.len();
    // #12294: only a `new:` D/A reaches the owner-item check, so its refusal names the escapes (`_problem`, 2b2096bf06).
    let (evs, _) = ledger.write_ops(ctx, &plan.ops).map_err(|e| match e {
        IlError::Invalid(m) if m.contains("outside a copy block") => IlError::Invalid(format!(
            "{m}; in a new: line ~~~ is a fence, backslash-n a newline"
        )),
        e => e,
    })?;
    Ok((format!("wrote {n} op(s)"), evs))
}
