//! The dashboard documents `il_dashboard_sync.py` creates (#12294 W3e-3).
//!
//! Why: the item an IL task, question or action gets, and the item a PM
//! ledger question gets, must be the document the script writes, key order
//! included (the body is sent as `json.dumps` text).
//! What: [`split_opts`], [`task_for`], [`with_detail`], [`new_decision`],
//! [`new_pm_decision`] and [`new_task`] (the shared `new_item` port in
//! `dashboard::pyadd::item`, which the add form uses too).
//! Test: `test_new_decision_shape`, `test_task_link`,
//! `test_options_split_and_always_one_recommended`, `test_shapes`,
//! `test_new_item`, `test_new_item_goal_is_the_mapped_dashboard_id_not_the_suffix`.

use super::{Crash, OPEN, cut, is_in, sv, truthy};
use crate::dashboard::pyadd::item::{dash_goal, dashboard_field, new_item};
use crate::il::Json;
use crate::il::json::obj;
use crate::pystr::strip;
use crate::pyval::{from_json, to_json};

/// The PM item fields whose text the mirrored summary carries (`TEXT_FIELDS`).
pub const TEXT_FIELDS: [&str; 8] = [
    "text",
    "body",
    "detail",
    "details",
    "why",
    "note",
    "summary",
    "description",
];

/// The Architect's own project and session (the script's literals; the
/// product's names, not a user's).
pub const PROJECT: &str = "architect";
/// See [`PROJECT`].
pub const SESSION: &str = "tm-architect";

fn raised(e: &str) -> Crash {
    match e.split_once(": ") {
        Some((class, text)) => Crash::new(class, text),
        None => Crash::new("Exception", e),
    }
}

fn str_or_crash<'a>(v: &'a Json, method: &str) -> Result<&'a str, Crash> {
    v.as_str().ok_or_else(|| {
        Crash::new(
            "AttributeError",
            format!(
                "'{}' object has no attribute '{method}'",
                crate::ilcron::type_name(v)
            ),
        )
    })
}

/// `il_remind.dashboard_field(t)`.
///
/// # Errors
/// A reminder the script cannot read.
pub fn reminder_field(t: &Json) -> Result<Option<Json>, Crash> {
    dashboard_field(&from_json(t))
        .map(|r| r.as_ref().map(to_json))
        .map_err(|e| raised(&e))
}

/// Why: a label holding `|` is several options, and the dashboard refuses an open decision with none recommended.
/// What: `split_opts(opts)`: `(label, recommended)` per non-blank `|` part;
/// a trailing `*` or `rec` marks it; with none marked, the first is.
/// Test: `test_options_split_and_always_one_recommended`, `test_string_opts_and_per_session_stores`.
///
/// # Errors
/// An option that is neither a string nor an object.
pub fn split_opts(opts: Option<&Json>) -> Result<Vec<(String, bool)>, Crash> {
    let list: Vec<Json> = match opts.filter(|v| v.truthy()) {
        None => Vec::new(),
        Some(Json::Arr(a)) => a.clone(),
        Some(Json::Str(s)) => s.chars().map(|c| Json::Str(c.to_string())).collect(),
        Some(Json::Obj(m)) => m.iter().map(|(k, _)| Json::Str(k.clone())).collect(),
        Some(v) => {
            return Err(Crash::new(
                "TypeError",
                format!("'{}' object is not iterable", crate::ilcron::type_name(v)),
            ));
        }
    };
    let mut out = Vec::new();
    for o in &list {
        let (label, rec) = match o {
            Json::Str(s) => (s.clone(), false),
            Json::Obj(_) => (
                o.get("l").map_or_else(String::new, Json::py_str),
                truthy(o, "rec"),
            ),
            other => return Err(super::docs::no_get(other)),
        };
        for part in label.split('|') {
            let part = strip(part);
            if !part.is_empty() {
                let name = strip(part.trim_end_matches('*')).to_owned();
                out.push((name, rec || part.ends_with('*')));
            }
        }
    }
    if !out.is_empty() && !out.iter().any(|(_, r)| *r) {
        out[0].1 = true;
    }
    Ok(out)
}

pub(crate) fn no_get(v: &Json) -> Crash {
    Crash::new(
        "AttributeError",
        format!(
            "'{}' object has no attribute 'get'",
            crate::ilcron::type_name(v)
        ),
    )
}

/// `sorted(split_opts(opts), key=lambda o: not o[1])`: recommended first, stable.
fn sorted_opts(opts: Option<&Json>) -> Result<Vec<(String, bool)>, Crash> {
    let all = split_opts(opts)?;
    let (mut rec, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|(_, r)| *r);
    rec.extend(rest);
    Ok(rec)
}

fn options(opts: &[(String, bool)]) -> Json {
    Json::Arr(
        opts.iter()
            .map(|(l, r)| {
                let label = if *r {
                    format!("{l} (Recommended)")
                } else {
                    l.clone()
                };
                obj([
                    ("label", label.into()),
                    ("desc", "".into()),
                    ("recommended", (*r).into()),
                ])
            })
            .collect(),
    )
}

/// `(goal or "").split(",")[0].strip()`.
fn first_goal(v: Option<&Json>) -> Result<String, Crash> {
    match v.filter(|v| v.truthy()) {
        None => Ok(String::new()),
        Some(g) => Ok(strip(str_or_crash(g, "split")?.split(',').next().unwrap_or("")).to_owned()),
    }
}

/// Why: a D/A names the task it is about, never a guess.
/// What: `task_for(i, il)`: the item's own `task`, else the only open task
/// of its first goal, else `None`.
/// Test: `test_task_link`.
///
/// # Errors
/// A goal that is not text.
pub fn task_for(i: &Json, il: Option<&Json>) -> Result<Option<Json>, Crash> {
    if let Some(t) = i.get("task").filter(|v| v.truthy()) {
        return Ok(Some(t.clone()));
    }
    let goal = Json::Str(first_goal(i.get("goal"))?);
    let open: Vec<&Json> = il
        .map(|il| il.arr("tasks"))
        .unwrap_or(&[])
        .iter()
        .filter(|t| super::py_eq_opt(t.get("goal"), Some(&goal)) && is_in(t, "status", &OPEN))
        .collect();
    Ok(match open.as_slice() {
        [t] => Some(t.get("id").cloned().unwrap_or(Json::Null)),
        _ => None,
    })
}

/// Why: a card is never published without an explanation, and no placeholder stands in for one.
/// What: `with_detail(doc, text)` at 7f06bcbfe9: `detail` is the stripped
/// text; under 120 characters the card is `brief_pending` with a
/// `brief_request` `{at: now, by: "il-sync"}`, so the Architect writes the brief
/// before the owner sees it.
/// Test: `test_no_text_goes_to_the_architect_not_to_the_owner`, `test_new_decision_shape`.
pub fn with_detail(doc: &mut Json, text: &str, now: &str) {
    let text = strip(text).to_owned();
    let short = text.chars().count() < 120;
    doc.set("detail", text);
    if short {
        doc.set("status", "brief_pending");
        doc.set(
            "brief_request",
            obj([("at", now.into()), ("by", "il-sync".into())]),
        );
    }
}

/// Why: an unanswered earlier card of the same question already holds the explanation and the
/// option descriptions; a new card reuses them rather than starting from the bare title.
/// What: the `prior` block of `new_decision` at 7f06bcbfe9: a non-empty `options` list becomes
/// the doc's options (each object cut to `label`, `desc`, `recommended`, `markers`), a non-blank
/// `summary` the summary; returns the prior's stripped `detail` (empty when it has none).
/// Test: `test_unanswered_prior_text_and_options_carry_over`.
fn carry_prior(doc: &mut Json, prior: Option<&Json>) -> String {
    let Some(p) = prior else {
        return String::new();
    };
    if let Some(Json::Arr(opts)) = p.get("options")
        && !opts.is_empty()
    {
        let keep = ["label", "desc", "recommended", "markers"];
        let kept: Vec<Json> = opts
            .iter()
            .filter(|o| matches!(o, Json::Obj(_)))
            .map(|o| {
                let mut c = Json::Obj(Vec::new());
                for k in keep {
                    if let Some(v) = o.get(k) {
                        c.set(k, v.clone());
                    }
                }
                c
            })
            .collect();
        doc.set("options", Json::Arr(kept));
    }
    let text = |k: &str| {
        p.get(k)
            .filter(|v| v.truthy())
            .map_or_else(String::new, |v| strip(&v.py_str()).to_owned())
    };
    let summary = text("summary");
    if !summary.is_empty() {
        doc.set("summary", summary);
    }
    text("detail")
}

/// The script's literal default goal of an IL D/A (`"<PREFIX>G01"`), which no `goal_prefix` changes.
/// Test: `test_new_decision_shape`.
pub fn default_goal() -> String {
    // #12294: built from the prefix so the source carries no ledger id.
    format!("{}G01", super::PREFIX)
}

/// Why: an open IL question or action gets the dashboard item the page renders.
/// What: `new_decision(i, il=il)`: kind decision (D) or action, the goal
/// mapped through `datg.dash_goal` (with the state) or with the prefix
/// stripped, projects and session of the Architect, the linked task, the
/// options recommended first, and a `detail` ([`with_detail`], stamped `now`);
/// `prior` ([`super::prior::find_prior`]) supplies detail, summary and options.
/// Test: `test_new_decision_shape`, `test_task_link`,
/// `test_options_split_and_always_one_recommended`,
/// `test_unanswered_prior_text_and_options_carry_over`.
///
/// # Errors
/// A value the script cannot handle.
pub fn new_decision(
    i: &Json,
    prefix: &str,
    il: Option<&Json>,
    prior: Option<&Json>,
    now: &str,
    warn: &mut String,
) -> Result<Json, Crash> {
    let id = i.get("id").cloned().unwrap_or(Json::Null);
    let id_text = id.py_str();
    let raw_goal = match i.get("goal").filter(|v| v.truthy()) {
        Some(g) => g.clone(),
        None => Json::Str(default_goal()),
    };
    let first = strip(
        str_or_crash(&raw_goal, "split")?
            .split(',')
            .next()
            .unwrap_or(""),
    )
    .to_owned();
    let mut goal = first.strip_prefix(prefix).unwrap_or(&first).to_owned();
    if let Some(st) = il {
        // D5i: the mapped dashboard id, never the IL id suffix.
        let task = st
            .arr("tasks")
            .iter()
            .find(|t| super::py_eq_opt(t.get("id"), i.get("task")))
            .map_or(crate::pyjson_load::PyValue::Null, from_json);
        goal = dash_goal(&from_json(st), Some(&from_json(&raw_goal)), &task, warn)
            .map_err(|e| raised(&e))?;
    }
    let is_d = id_text.rsplit('-').next().unwrap_or("").starts_with('D');
    let title = match i.get("title").filter(|v| v.truthy()) {
        Some(t) => t.clone(),
        None => id.clone(),
    };
    let goal = if goal.is_empty() {
        "G01".to_owned()
    } else {
        goal
    };
    let kind = if is_d { "decision" } else { "action" };
    let mut doc = obj([
        ("kind", kind.into()),
        ("il", id.clone()),
        ("title", title.clone()),
        ("summary", title.clone()),
        ("goal", goal.into()),
        ("projects", Json::Arr(vec![PROJECT.into()])),
        ("session", SESSION.into()),
        ("status", "open".into()),
    ]);
    if let Some(task) = task_for(i, il)?.filter(Json::truthy) {
        doc.set("task", task);
    }
    let title_text = str_or_crash(&title, "lower")?;
    // a canary is marked so the page hides it.
    if title_text.to_lowercase().starts_with("selftest canary") {
        doc.set("selftest", true);
    }
    let opts = sorted_opts(i.get("opts"))?;
    if !opts.is_empty() {
        doc.set("options", options(&opts));
    }
    // See 7f06bcbfe9: every D and A carries a detail, the prior card's when there is one.
    let detail = carry_prior(&mut doc, prior);
    let text = if detail.is_empty() {
        title_text.to_owned()
    } else {
        detail
    };
    with_detail(&mut doc, &text, now);
    Ok(doc)
}

/// Why: an open PM question or action the Architect must see becomes a dashboard D or B.
/// What: `new_pm_decision(i, session, project)`: `None` for a question with
/// no real options (the PM is asked for a proposal, never one invented); the
/// title carries the session, the summary the item's text fields; a short D
/// is `brief_pending` ([`with_detail`], stamped `now`).
/// Test: `test_shapes`, `test_pm_decision_with_no_text_goes_to_the_architect`.
///
/// # Errors
/// An option the script cannot read.
pub fn new_pm_decision(
    i: &Json,
    session: &str,
    project: &str,
    now: &str,
) -> Result<Option<Json>, Crash> {
    new_pm_decision_with_alerts(i, session, project, now, &mut Vec::new())
}

/// Why: a PM item reaches the owner whole, and the sweep says when it was not (#12294).
/// What: `new_pm_decision(i, session, project, alerts)` at 7f06bcbfe9: the
/// title without a cut tail (`uncut`) and a cut-note in the summary; a field
/// holding a command outside a copy block is replaced by a pointer; each case
/// adds a line to `alerts`. No text tells the reader to ask a session.
/// Test: `ilsync_goldens_replay_against_the_port` (`pm-sweep-cut-title`,
/// `pm-sweep-inline-command`), `test_pm_card_text_never_sends_the_reader_to_ask`.
///
/// # Errors
/// An option the script cannot read.
pub fn new_pm_decision_with_alerts(
    i: &Json,
    session: &str,
    project: &str,
    now: &str,
    alerts: &mut Vec<String>,
) -> Result<Option<Json>, Crash> {
    let is_d = sv(i, "kind") == Some("question");
    let opts = sorted_opts(i.get("opts"))?;
    if is_d && opts.is_empty() {
        return Ok(None);
    }
    let id = i.get("id").cloned().unwrap_or(Json::Null).py_str();
    let raw = i.get("title").filter(|v| v.truthy()).map(Json::py_str);
    // #12294: `oic.uncut(i.get("title") or i["id"])`: the cut tail goes, and the summary says so.
    let (head, cut) = super::owner_uncut::uncut(raw.as_deref().unwrap_or(&id));
    // See 7f06bcbfe9: the card states the cut; the alert names the PM, never "ask <session>".
    let note = if cut {
        "\nThe PM ledger cut this title at its source."
    } else {
        ""
    };
    if cut {
        let raw = raw.unwrap_or_default();
        let chars: Vec<char> = raw.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(40)..].iter().collect();
        alerts.push(format!(
            "{id}: title was cut at the PM ledger ({}); written without the cut tail, the PM must refile it whole ({session})",
            crate::pystr::py_repr(&tail)
        ));
    }
    let mut full = vec![head.clone()];
    for k in TEXT_FIELDS {
        if let Some(v) = i.get(k).filter(|v| v.truthy()) {
            let text = strip(&v.py_str()).to_owned();
            if !text.is_empty() {
                full.push(text);
            }
        }
    }
    let joined = full.join("\n");
    let mut doc = obj([
        ("kind", (if is_d { "decision" } else { "blocker" }).into()),
        ("il", i.get("id").cloned().unwrap_or(Json::Null)),
        ("title", format!("{session}: {head}").into()),
        (
            "summary",
            format!("{joined}{note} (PM ledger {id}, {session})").into(),
        ),
        ("goal", "G01".into()),
        ("projects", Json::Arr(vec![project.into()])),
        ("session", session.into()),
        ("status", "open".into()),
    ]);
    if let Some(t) = i.get("task").filter(|v| v.truthy()) {
        doc.set("task", t.clone());
    }
    if is_d {
        doc.set("options", options(&opts));
        with_detail(&mut doc, &joined, now);
    }
    super::owner_uncut::guard_fields(&mut doc, &id, session, alerts);
    Ok(Some(doc))
}

/// Why: every IL task has one dashboard T item, created with its acceptance criteria.
/// What: `new_item(t, il=il)` through the shared port, stamped `now` when parked.
/// Test: `test_new_item`, `test_new_item_goal_is_the_mapped_dashboard_id_not_the_suffix`,
/// `test_parked_overflow_task_gets_a_parked_item_once`.
///
/// # Errors
/// A value the script cannot handle.
pub fn new_task(
    t: &Json,
    prefix: &str,
    il: Option<&Json>,
    now: &str,
    warn: &mut String,
) -> Result<Json, Crash> {
    let st = il.map(from_json);
    new_item(&from_json(t), prefix, st.as_ref(), now, warn)
        .map(|d| to_json(&d))
        .map_err(|e| raised(&e))
}

/// `json.dumps(v)`: default separators, ASCII.
pub fn dumps(v: &Json) -> String {
    crate::ctxwatch::ascii(&v.dump_spaced())
}

/// `print(...)` text cut as the script cuts a title: `s[:n]`.
pub fn head(s: &Json, n: usize) -> String {
    cut(&s.py_str(), n)
}
