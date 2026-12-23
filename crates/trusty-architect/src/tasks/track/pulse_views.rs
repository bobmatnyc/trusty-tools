//! `task_pulse.py`'s read verbs: `ref_times`, `cmd_signals`, `cmd_stale`,
//! `cmd_wip`, `cmd_status` and `cmd_compliance`, with their text lines.
//!
//! Why: the pulse reports which open tasks went quiet, how each ledger
//! stands against its WIP cap, and whether PMs tag enough of their work to
//! meet the D09 refuse bar; the poller cutover needs the same lines.
//! What: pure functions over inputs the caller reads: [`ref_times`] and
//! [`signals`] take the command runner (`runner(cmd) -> stdout or None`,
//! the script's `cfg["runner"]`), [`stale`] the dashboard items, [`wip`]
//! the loaded ledgers, [`compliance`] the PM messages and compliance
//! misses, [`read_jsonl`] one file's text. [`signals`] returns the
//! `last_signal_at` updates as [`DashWrite`]s for the trial dashboard log
//! (#12293); no store is written here.
//! Departures: a `gh pr view` answer that is not a JSON object, or a
//! `gh run list` answer that is not a list, reads as no signal (the script
//! raised `AttributeError` or `TypeError`). With no store there is no
//! version conflict, so `signals` never prints `conflict (rerun)`. A ref
//! whose repo, path or branch starts with `-` runs no command and has no
//! signal (#12471; the script passed it to `gh` or `git` as an option).
//! Source: the bundled `task_pulse.py`.
//! Test: `pulse_views_match_python`, `ref_times_refuses_option_shaped_arguments`.
// #12471: W3d3 item c.

use super::drive_io::{DashWrite, ascii, gm_iso};
use super::pulse::{epoch, epoch_of};
use super::steer::Item;
use super::tag_pulse::has_task;
use crate::il::json::{Json, obj};
use crate::il::wip::wip_cap;
use crate::poller::pyfmt::py_float_repr;
use crate::pystr::{is_digit, is_word};

/// `REPORTABLE`: the message kinds the compliance count reads.
pub const REPORTABLE: [&str; 5] = ["progress", "done", "head", "blocker", "decision"];
/// `EARLIEST_REFUSE`.
pub const EARLIEST_REFUSE: &str = "2026-11-24";

/// The script's command runner: stdout on exit 0, else `None`.
pub type Runner<'a> = dyn FnMut(&[String]) -> Option<String> + 'a;

fn cmd(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

/// `REF_PR.match(ref)`: `^([\w.-]+/[\w.-]+)#(\d+)$` as `(repo, number)`.
fn ref_pr(r: &str) -> Option<(String, String)> {
    let r = r.strip_suffix('\n').unwrap_or(r); // `$` also matches before a final newline
    let (repo, num) = r.split_once('#')?;
    let part = |s: &str| !s.is_empty() && s.chars().all(|c| is_word(c) || c == '.' || c == '-');
    let (owner, name) = repo.split_once('/')?;
    (part(owner) && part(name) && !num.is_empty() && num.chars().all(is_digit))
        .then(|| (repo.to_owned(), num.to_owned()))
}

/// Why: a task's verified signals are its PR's update and checks, its
/// branch's last commit and its CI runs, never the PM's own report.
/// What: `ref_times(ref, runner)`: `owner/repo#N` reads `gh pr view`,
/// `git:<dir>:<branch>` reads `git log -1`, `ci:<repo>:<branch>` reads
/// `gh run list`; the epochs after 2000-01-01.
/// Test: `pulse_views_match_python`.
pub fn ref_times(r: &str, runner: &mut Runner<'_>) -> Vec<f64> {
    let mut out: Vec<Json> = Vec::new();
    let parsed = |s: Option<String>, empty: &str| {
        Json::parse(s.as_deref().filter(|s| !s.is_empty()).unwrap_or(empty)).ok()
    };
    // #12471: a ref-derived argument starting with `-` would be read as an
    // option (`--output=/file`); such a ref runs nothing and has no signal.
    let opt = |s: &str| s.starts_with('-');
    if let Some((repo, n)) = ref_pr(r).filter(|(repo, _)| !opt(repo)) {
        let j = runner(&cmd(&[
            "gh",
            "pr",
            "view",
            &n,
            "-R",
            &repo,
            "--json",
            "updatedAt,statusCheckRollup",
        ]));
        if let Some(d @ Json::Obj(_)) = parsed(j, "{}") {
            out.push(d.get("updatedAt").cloned().unwrap_or(Json::Null));
            let checks = d
                .get("statusCheckRollup")
                .and_then(Json::as_arr)
                .unwrap_or_default();
            for c in checks.iter().filter(|c| matches!(c, Json::Obj(_))) {
                out.push(c.get("completedAt").cloned().unwrap_or(Json::Null));
            }
        }
    } else if let Some(rest) = r.strip_prefix("git:").filter(|s| s.contains(':')) {
        let (path, branch) = rest.split_once(':').unwrap_or_default();
        if opt(path) || opt(branch) {
            return Vec::new();
        }
        let s = runner(&cmd(&[
            "git",
            "-C",
            path,
            "log",
            "-1",
            "--format=%cI",
            branch,
        ]));
        out.push(crate::pystr::strip(&s.unwrap_or_default()).into());
    } else if let Some(rest) = r.strip_prefix("ci:").filter(|s| s.contains(':')) {
        let (repo, branch) = rest.split_once(':').unwrap_or_default();
        if opt(repo) || opt(branch) {
            return Vec::new();
        }
        let j = runner(&cmd(&[
            "gh",
            "run",
            "list",
            "-R",
            repo,
            "-b",
            branch,
            "-L",
            "1",
            "--json",
            "createdAt,updatedAt",
        ]));
        if let Some(Json::Arr(runs)) = parsed(j, "[]") {
            for run in runs.iter().filter(|x| matches!(x, Json::Obj(_))) {
                for k in ["createdAt", "updatedAt"] {
                    out.push(run.get(k).cloned().unwrap_or(Json::Null));
                }
            }
        }
    }
    out.iter()
        .filter(|x| x.truthy())
        .filter_map(|x| epoch(&x.py_str()))
        .filter(|t| *t != 0.0 && *t > 946_684_800.0)
        .collect()
}

/// The refs of an item as Python iterates them (a string by character).
fn refs(v: &Json) -> Vec<String> {
    match v {
        Json::Arr(a) => a.iter().map(Json::py_str).collect(),
        Json::Str(s) => s.chars().map(String::from).collect(),
        Json::Obj(m) => m.iter().map(|(k, _)| k.clone()).collect(),
        _ => Vec::new(),
    }
}

fn open_task(d: &Json) -> bool {
    d.s("kind") == "task" && d.get("status").and_then(Json::as_str) == Some("open")
}

/// Why: `last_signal_at` is the one verified freshness stamp per task.
/// What: `cmd_signals(cfg)` over `items`: one line per open task with refs,
/// and the update of each newer stamp (none when `dry`).
/// Test: `pulse_views_match_python`.
pub fn signals(
    items: &[Item],
    runner: &mut Runner<'_>,
    dry: bool,
) -> (Vec<String>, Vec<DashWrite>) {
    let (mut lines, mut writes) = (Vec::new(), Vec::new());
    for d in items {
        let x = &d.data;
        let Some(rs) = x.get("refs").filter(|r| r.truthy()) else {
            continue;
        };
        if !open_task(x) {
            continue;
        }
        let times: Vec<f64> = refs(rs).iter().flat_map(|r| ref_times(r, runner)).collect();
        let Some(max) = times.iter().copied().reduce(f64::max) else {
            lines.push(format!("{}: no signal found", d.id));
            continue;
        };
        let new = gm_iso(max);
        let old = x.get("last_signal_at");
        if epoch_of(old).filter(|e| *e != 0.0).unwrap_or(0.0) >= max {
            let shown = old.map_or_else(|| "None".to_owned(), Json::py_str);
            lines.push(format!("{}: unchanged {shown}", d.id));
        } else if dry {
            lines.push(format!("{}: dry-run last_signal_at {new}", d.id));
        } else {
            writes.push(DashWrite {
                op: "update",
                coll: "items",
                id: d.id.clone(),
                version: d.version,
                data: obj([("last_signal_at", new.as_str().into())]),
            });
            lines.push(format!("{}: last_signal_at {new}", d.id));
        }
    }
    (lines, writes)
}

/// `round(x, 1)`.
fn round1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

fn or_empty(d: &Json, k: &str) -> Json {
    d.get(k).cloned().unwrap_or_else(|| "".into())
}

/// Why: an open task with no verified signal for a day needs a look.
/// What: `cmd_stale(cfg, hours)`: open, unparked tasks whose last signal
/// (else creation) is at least `hours` old, oldest first.
/// Test: `pulse_views_match_python`.
pub fn stale(items: &[Item], now: f64, hours: f64) -> Vec<Json> {
    let mut out: Vec<(f64, Json)> = Vec::new();
    for d in items {
        let x = &d.data;
        if !open_task(x) || x.get("parked").is_some_and(Json::truthy) {
            continue;
        }
        let sig = epoch_of(x.get("last_signal_at"));
        let Some(basis) = sig.or_else(|| epoch_of(x.get("created"))) else {
            continue;
        };
        if (now - basis) / 3600.0 < hours {
            continue;
        }
        let age = round1((now - basis) / 3600.0);
        let row = obj([
            ("id", d.id.as_str().into()),
            ("il", or_empty(x, "il")),
            ("signal_age_h", Json::Float(age)),
            ("has_signal", Json::Bool(sig.is_some())),
            ("last_msg_at", or_empty(x, "last_msg_at")),
            ("session", or_empty(x, "session")),
            ("title", or_empty(x, "title")),
        ]);
        out.push((age, row));
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().map(|(_, r)| r).collect()
}

/// Python `x or "-"` of a row field.
fn or_dash(v: Option<&Json>) -> String {
    v.filter(|v| v.truthy())
        .map_or_else(|| "-".to_owned(), Json::py_str)
}

/// One `stale` text line.
pub fn stale_line(r: &Json) -> String {
    let age = r.get("signal_age_h").and_then(|v| {
        if let Json::Float(f) = v {
            Some(*f)
        } else {
            None
        }
    });
    let never = if r.get("has_signal") == Some(&Json::Bool(true)) {
        ""
    } else {
        " (never; age since created)"
    };
    format!(
        "{} il={} no signal for {}h{never} last_msg={} {} {}",
        r.s("id"),
        or_dash(r.get("il")),
        py_float_repr(age.unwrap_or(0.0)),
        or_dash(r.get("last_msg_at")),
        r.get("session").map_or_else(String::new, Json::py_str),
        r.get("title").map_or_else(String::new, Json::py_str),
    )
}

/// Why: a ledger over its WIP cap must finish, park or fold work.
/// What: `cmd_wip(cfg)` over `(session, state)` per distinct ledger: the
/// active count against the cap, the parked count, the three quietest
/// active tasks (newest of signal, message and creation).
/// Test: `pulse_views_match_python`.
pub fn wip(ledgers: &[(String, Json)]) -> Vec<Json> {
    let mut rows = Vec::new();
    for (session, st) in ledgers {
        let tasks = st.arr("tasks");
        let fresh = |t: &Json| {
            ["last_signal_at", "last_msg_at", "created"]
                .iter()
                .filter_map(|k| epoch_of(t.get(k)))
                .reduce(f64::max)
                .unwrap_or(0.0)
        };
        let status = |t: &Json| t.get("status").and_then(Json::as_str).map(str::to_owned);
        let mut act: Vec<&Json> = tasks
            .iter()
            .filter(|t| matches!(status(t).as_deref(), Some("open" | "running")))
            .collect();
        let active = act.len();
        act.sort_by(|a, b| fresh(a).total_cmp(&fresh(b)));
        let quiet: Vec<Json> = act
            .iter()
            .take(3)
            .map(|t| {
                let f = fresh(t);
                obj([
                    ("id", t.get("id").cloned().unwrap_or(Json::Null)),
                    (
                        "last",
                        if f != 0.0 {
                            gm_iso(f).into()
                        } else {
                            "never".into()
                        },
                    ),
                    ("title", or_empty(t, "title")),
                ])
            })
            .collect();
        let parked = tasks
            .iter()
            .filter(|t| status(t).as_deref() == Some("parked"))
            .count();
        rows.push(obj([
            ("session", session.as_str().into()),
            ("code", st.get("code").cloned().unwrap_or(Json::Null)),
            ("active", Json::Int(active as i64)),
            ("cap", Json::Int(wip_cap(st))),
            ("parked", Json::Int(parked as i64)),
            ("quietest", Json::Arr(quiet)),
        ]));
    }
    rows
}

/// The `wip` text lines of one row.
pub fn wip_lines(r: &Json) -> String {
    let (active, cap) = (r.i("active").unwrap_or(0), r.i("cap").unwrap_or(0));
    let over = if active > cap { " OVER CAP" } else { "" };
    let code = r
        .get("code")
        .map_or_else(|| "None".to_owned(), Json::py_str);
    let mut out = format!(
        "{} ({code}): active {active}/{cap}, parked {}{over}\n",
        r.s("session"),
        r.i("parked").unwrap_or(0)
    );
    for q in r.arr("quietest") {
        let id = q.get("id").map_or_else(|| "None".to_owned(), Json::py_str);
        let title = q.get("title").map_or_else(String::new, Json::py_str);
        out.push_str(&format!("  quiet: {id} last={} {title}\n", q.s("last")));
    }
    out
}

/// `read_jsonl` over one file's text: the lines that are JSON objects.
pub fn read_jsonl(text: &str) -> Vec<Json> {
    text.lines()
        .filter_map(|l| match Json::parse(l) {
            Ok(v @ Json::Obj(_)) => Some(v),
            _ => None,
        })
        .collect()
}

fn pct_of(tagged: i64, total: i64) -> f64 {
    format!("{:.1}", 100.0 * tagged as f64 / total as f64)
        .parse()
        .unwrap_or(0.0)
}

/// Why: D09: refuse mode only after 14 days at 90% or more, and not before
/// [`EARLIEST_REFUSE`].
/// What: `cmd_compliance(cfg, days)` over the PM messages and the
/// dispatch/relay misses: per sender tagged and untagged counts of the
/// [`REPORTABLE`] kinds in the window, the total, and the bar's blockers.
/// Test: `pulse_views_match_python`.
pub fn compliance(msgs: &[Json], misses: &[Json], now: f64, days: i64) -> Json {
    let lo = now - days as f64 * 86400.0;
    let mut per: std::collections::BTreeMap<String, (i64, i64)> = Default::default();
    for m in msgs {
        let Some(t) = epoch_of(m.get("ts")) else {
            continue;
        };
        let kind = m
            .get("kind")
            .filter(|k| k.truthy())
            .map_or_else(String::new, Json::py_str);
        if t < lo || t > now || !REPORTABLE.contains(&kind.as_str()) {
            continue;
        }
        let row = per.entry(super::pulse::sender_of(m)).or_default();
        let text = m
            .get("text")
            .filter(|v| v.truthy())
            .map_or_else(String::new, Json::py_str);
        if has_task(&text) {
            row.0 += 1;
        } else {
            row.1 += 1;
        }
    }
    let (mut tg, mut tot) = (0, 0);
    let rows: Vec<Json> = per
        .into_iter()
        .map(|(who, (t, u))| {
            (tg, tot) = (tg + t, tot + t + u);
            obj([
                ("pm", who.into()),
                ("tagged", Json::Int(t)),
                ("untagged", Json::Int(u)),
                ("total", Json::Int(t + u)),
                ("pct", Json::Float(pct_of(t, t + u))),
            ])
        })
        .collect();
    let pct = if tot != 0 { pct_of(tg, tot) } else { 0.0 };
    let missed = misses
        .iter()
        .filter(|r| epoch_of(r.get("ts")).filter(|e| *e != 0.0).unwrap_or(0.0) >= lo)
        .count();
    let mut blockers: Vec<Json> = Vec::new();
    if epoch(EARLIEST_REFUSE).is_some_and(|e| now < e) {
        blockers.push(format!("before {EARLIEST_REFUSE}").into());
    }
    if pct < 90.0 || tot == 0 {
        blockers.push(format!("{}% < 90% over {days} days", py_float_repr(pct)).into());
    }
    obj([
        ("days", Json::Int(days)),
        (
            "kinds",
            Json::Arr(REPORTABLE.iter().map(|k| Json::from(*k)).collect()),
        ),
        ("per_pm", Json::Arr(rows)),
        ("tagged", Json::Int(tg)),
        ("total", Json::Int(tot)),
        ("pct", Json::Float(pct)),
        ("dispatch_relay_misses", Json::Int(missed as i64)),
        ("refuse_eligible", Json::Bool(blockers.is_empty())),
        ("blockers", Json::Arr(blockers)),
    ])
}

/// The `compliance` text lines.
pub fn compliance_lines(c: &Json) -> String {
    let f = |v: Option<&Json>| match v {
        Some(Json::Float(x)) => py_float_repr(*x),
        Some(v) => v.py_str(),
        None => String::new(),
    };
    let mut out = String::new();
    for r in c.arr("per_pm") {
        out.push_str(&format!(
            "{}: {} tagged, {} untagged, {}%\n",
            r.s("pm"),
            r.i("tagged").unwrap_or(0),
            r.i("untagged").unwrap_or(0),
            f(r.get("pct"))
        ));
    }
    let kinds: Vec<String> = c.arr("kinds").iter().map(Json::py_str).collect();
    let bar = if c.get("refuse_eligible") == Some(&Json::Bool(true)) {
        "met".to_owned()
    } else {
        let b: Vec<String> = c.arr("blockers").iter().map(Json::py_str).collect();
        format!("not met ({})", b.join("; "))
    };
    out.push_str(&format!(
        "all: {}/{} = {}% over {} days ({}); {} dispatch/relay misses; refuse bar: {bar}\n",
        c.i("tagged").unwrap_or(0),
        c.i("total").unwrap_or(0),
        f(c.get("pct")),
        c.i("days").unwrap_or(0),
        kinds.join("/"),
        c.i("dispatch_relay_misses").unwrap_or(0),
    ));
    out
}

/// `json.dumps(v, indent=1)` (ASCII-escaped).
pub fn dumps_indent1(v: &Json) -> String {
    ascii(&v.dump_pretty())
}
