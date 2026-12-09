//! `dashboard_harness.build`: the Live snapshot.
//!
//! Why: one read-only answer for `GET /api/harness` — every PM session with
//! its state, status, subagents and tasks, the Architect's own band, the
//! message log and the modified-docs list.
//! What: the inbox files (live, feed, messages, relays, events), the store
//! docs and the transcript tree are merged in Python's order; `fast` skips
//! the docs scan. `dashboard_archctx.architect_ctx` is a W4b view and comes
//! in as [`Input::architect_ctx`].
//! Test: `harness_build_matches_python` (src/dashboard/harness/tests.rs).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use super::agents::collect_agents;
use super::docs::{DocScan, send_value};
use super::files::{
    dir_mtime, encode_cwd, fold_worktree, name_dirs, push, read_json, session_cwds, session_sids,
    tail_json,
};
use super::status::{
    architect_state, collect_messages, factory_sessions, map_state, session_status, session_tasks,
};
use super::text::one_line;
use super::timing::{Stage, StageTimer};
use super::{ACTIVITY_S, HarnessState, WINDOW_S};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str, truthy};

/// `architect_ctx(projects_dir, architect root)`: the Architect's context
/// band dict.
pub(crate) type ArchCtx<'a> = &'a dyn Fn(&Path, Option<&str>) -> Result<PyValue, String>;

/// Everything `build(...)` reads besides the files.
pub(crate) struct Input<'a> {
    /// `inbox/`.
    pub(crate) inbox: &'a Path,
    /// `<claude config>/projects`.
    pub(crate) projects_dir: &'a Path,
    /// The `sessions` store docs' `data`.
    pub(crate) sessions: &'a [PyValue],
    /// The `items` store docs' `data`.
    pub(crate) items: &'a [PyValue],
    /// The `goals` store docs' `data`.
    pub(crate) goals: &'a [PyValue],
    /// `{session: cwd}` from the session docs' projects.
    pub(crate) project_cwds: &'a [(String, String)],
    /// `{project: root}`.
    pub(crate) roots: &'a [(String, String)],
    /// `meta/settings` `user_state`.
    pub(crate) user_state: &'a PyValue,
    /// The live tmux sessions, `None` when unknown.
    pub(crate) tmux: Option<&'a BTreeSet<String>>,
    /// Skip the docs scan.
    pub(crate) fast: bool,
    /// `time.time()`.
    pub(crate) now: f64,
    /// `dashboard_archctx.architect_ctx`.
    pub(crate) architect_ctx: ArchCtx<'a>,
}

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

fn int(n: i64) -> PyValue {
    PyValue::Int(PyInt::Small(n))
}

fn set(d: &mut Vec<(String, PyValue)>, k: &str, v: PyValue) {
    match d.iter_mut().find(|(x, _)| x == k) {
        Some(slot) => slot.1 = v,
        None => d.push((k.to_owned(), v)),
    }
}

fn str_key(v: Option<&PyValue>) -> Option<&str> {
    match v? {
        PyValue::Str(x) => Some(x),
        _ => None,
    }
}

/// `build(...)`: the snapshot dict, untimed. #12718: the server calls
/// [`build_timed`]; this entry stays for the Python-parity tests.
///
/// # Errors
/// `architect_ctx` failed.
#[cfg(test)]
pub(crate) fn build(st: &HarnessState, inp: &Input<'_>) -> Result<PyValue, String> {
    build_timed(st, inp, &mut StageTimer::wall())
}

/// Why: #12718 — the server logs where a rebuild's time went.
/// What: [`build`], adding the inbox reads, `name_dirs`, the agent scan, the
/// docs scan (when it runs) and `architect_ctx` to `t`; the snapshot is the
/// same as [`build`]'s.
/// Test: `harness_timing_names_every_stage_once`,
/// `harness_timing_fast_build_skips_docs`.
///
/// # Errors
/// `architect_ctx` failed.
pub(crate) fn build_timed(
    st: &HarnessState,
    inp: &Input<'_>,
    t: &mut StageTimer<'_>,
) -> Result<PyValue, String> {
    let now = inp.now;
    let null = PyValue::Null;
    let empty = PyValue::Dict(Vec::new());
    // #12718: each stage below is timed in place; nothing else changes.
    let (live, feed) = t.time(Stage::Inbox, || {
        (
            read_json(&inp.inbox.join("dashboard-live.json")),
            read_json(&inp.inbox.join("dashboard-feed.json")),
        )
    });
    let live_ok = live.as_ref().is_some_and(truthy);
    let fsess = feed
        .as_ref()
        .and_then(|f| get(f, "sessions"))
        .filter(|v| matches!(v, PyValue::Dict(_)))
        .unwrap_or(&empty);
    let feed_ok = feed
        .as_ref()
        .and_then(|f| get(f, "sessions"))
        .is_some_and(truthy);
    let mut sources: Vec<(String, PyValue)> = vec![
        ("live".into(), s(if live_ok { "ok" } else { "missing" })),
        ("feed".into(), s(if feed_ok { "ok" } else { "missing" })),
        (
            "sessions".into(),
            s(if inp.sessions.is_empty() {
                "empty"
            } else {
                "ok"
            }),
        ),
        (
            "items".into(),
            s(if inp.items.is_empty() { "empty" } else { "ok" }),
        ),
    ];
    let live = live.unwrap_or(PyValue::Dict(Vec::new()));
    let mut docs: HashMap<&str, &PyValue> = HashMap::new();
    for d in inp.sessions {
        if let Some(n) = str_key(get(d, "name")) {
            docs.insert(n, d);
        }
    }
    let blocked_by: BTreeSet<&str> = inp
        .items
        .iter()
        .filter(|i| matches!(get(i, "status"), Some(PyValue::Str(x)) if x == "open"))
        .filter(|i| get(i, "blocks_session").is_some_and(truthy))
        .filter_map(|i| str_key(get(i, "session")))
        .collect();
    let (mut msgs, msrc) = t.time(Stage::Inbox, || collect_messages(inp.inbox, now));
    sources.extend(msrc);
    let mut last_kind: HashMap<String, String> = HashMap::new();
    for (_, m) in &msgs {
        if matches!(get(m, "dir"), Some(PyValue::Str(d)) if d == "in") {
            last_kind.insert(
                get(m, "session").map_or(String::new(), py_str),
                get(m, "kind").map_or(String::new(), py_str),
            );
        }
    }
    let ev_rows = t
        .time(Stage::Inbox, || {
            tail_json(&inp.inbox.join("events.jsonl"), 512 * 1024)
        })
        .unwrap_or_default();
    let mut cwds = session_cwds(&ev_rows, inp.project_cwds);
    let sids = session_sids(&ev_rows);
    set(
        &mut sources,
        "events",
        s(if cwds.is_empty() { "missing" } else { "ok" }),
    );
    let mut names: Vec<String> = match (&live, live_ok) {
        (PyValue::Dict(p), true) => p.iter().map(|(k, _)| k.clone()).collect(),
        _ => match fsess {
            PyValue::Dict(p) => p.iter().map(|(k, _)| k.clone()).collect(),
            _ => Vec::new(),
        },
    };
    names.sort();
    names.dedup();
    let placed: BTreeSet<&String> = cwds.iter().flat_map(|(_, ss)| ss).collect();
    let unplaced: Vec<String> = names
        .iter()
        .filter(|n| !placed.contains(n))
        .cloned()
        .collect();
    let taken: Vec<String> = cwds.iter().map(|(d, _)| d.clone()).collect();
    let named = t.time(Stage::NameDirs, || {
        name_dirs(inp.projects_dir, &unplaced, &taken)
    });
    for (d, ss) in named {
        for x in ss {
            push(&mut cwds, d.clone(), x);
        }
    }
    let dirs: Vec<String> = cwds.iter().map(|(d, _)| d.clone()).collect();
    let agents_by_dir = t.time(Stage::Agents, || {
        let mut cache = st.agents.lock().unwrap_or_else(|p| p.into_inner());
        collect_agents(&mut cache, inp.projects_dir, &dirs, now)
    });
    let have_dir = inp.projects_dir.is_dir();
    set(
        &mut sources,
        "agents",
        s(if have_dir { "ok" } else { "missing" }),
    );
    let live_state = |x: &str| {
        get(&live, x)
            .filter(|v| truthy(v))
            .and_then(|v| get(v, "state"))
            .cloned()
    };
    let mut owner: Vec<(String, String)> = Vec::new();
    for (d, ss) in &cwds {
        let named: Vec<&String> = ss.iter().filter(|x| names.contains(x)).collect();
        let mut pool: Vec<&String> = if named.is_empty() {
            ss.iter().collect()
        } else {
            named
        };
        pool.sort_by_key(|x| {
            (
                !matches!(live_state(x), Some(PyValue::Str(w)) if w == "working"),
                (*x).clone(),
            )
        });
        if let Some(o) = pool.first() {
            owner.push((d.clone(), (*o).clone()));
        }
    }
    let mut dir_owner = owner.clone();
    let arch_root = inp
        .roots
        .iter()
        .find(|(k, _)| k == "architect")
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty());
    let arch_dir = arch_root.map(|r| fold_worktree(&encode_cwd(r)));
    if let Some(a) = &arch_dir
        && !dir_owner.iter().any(|(d, _)| d == a)
    {
        dir_owner.push((a.clone(), "tm-architect".into()));
    }
    let doc_rows = if have_dir && !inp.fast {
        let scan = DocScan {
            dir_owner: &dir_owner,
            roots: inp.roots,
            architect_dir: arch_dir.as_deref(),
            names: &names,
        };
        // #12718: skip the scan while another build still holds it, rather
        // than queue behind it.
        match st.docs.try_lock() {
            Ok(mut ds) => Some(t.time(Stage::Docs, || ds.collect(inp.projects_dir, &scan, now))),
            Err(std::sync::TryLockError::Poisoned(p)) => Some(t.time(Stage::Docs, || {
                p.into_inner().collect(inp.projects_dir, &scan, now)
            })),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    } else {
        Some((Vec::new(), Vec::new()))
    };
    let scanned = doc_rows.is_some();
    let (doc_rows, sends) = doc_rows.unwrap_or_default();
    let docs_src = if inp.fast || !scanned {
        "pending"
    } else if !doc_rows.is_empty() {
        "ok"
    } else if have_dir {
        "empty"
    } else {
        "missing"
    };
    set(&mut sources, "docs", s(docs_src));
    let relays_ok = sources
        .iter()
        .any(|(k, v)| k == "relays" && matches!(v, PyValue::Str(x) if x == "ok"));
    if !sends.is_empty() && !relays_ok {
        set(&mut sources, "relays", s("ok"));
    }
    msgs.extend(sends.iter().map(|sd| (sd.epoch, send_value(sd))));
    msgs.sort_by_key(|m| m.0);
    let mut msg_at: HashMap<String, i64> = HashMap::new();
    for (e, m) in &msgs {
        let k = get(m, "session").map_or(String::new(), py_str);
        let slot = msg_at.entry(k).or_insert(0);
        *slot = (*slot).max(*e);
    }
    let mut agents_all = Vec::new();
    for (d, lst) in agents_by_dir {
        for a in lst {
            let o = sids.get(&a.sid).filter(|o| names.contains(o)).cloned();
            let o = o.or_else(|| owner.iter().find(|(x, _)| *x == d).map(|(_, v)| v.clone()));
            agents_all.push((o, a));
        }
    }
    let fac = factory_sessions(inp.goals);
    let mut sessions = Vec::new();
    for n in &names {
        let lv = get(&live, n).filter(|v| truthy(v)).unwrap_or(&empty);
        let fd = get(fsess, n).filter(|v| truthy(v)).unwrap_or(&empty);
        let doc = docs.get(n.as_str()).copied().unwrap_or(&empty);
        let raw = get(lv, "state")
            .filter(|v| truthy(v))
            .or_else(|| get(fd, "live_state"))
            .unwrap_or(&null);
        let idle = match lv {
            PyValue::Dict(p) if p.iter().any(|(k, _)| k == "idle_min") => get(lv, "idle_min"),
            _ => get(fd, "idle_min"),
        }
        .unwrap_or(&null);
        let blocked =
            blocked_by.contains(n.as_str()) || last_kind.get(n).is_some_and(|k| k == "blocker");
        let goal = super::text::str_or_empty(get(doc, "goal"));
        let (gid, gtitle) = goal.split_once(" · ").unwrap_or((&goal, ""));
        let mut ags: Vec<&super::agents::Agent> = agents_all
            .iter()
            .filter(|(o, a)| o.as_deref() == Some(n.as_str()) && matches!(a.state, "ok" | "slow"))
            .map(|(_, a)| a)
            .collect();
        ags.sort_by_key(|a| (u8::from(a.state != "ok"), -a.tokens));
        let states: Vec<&str> = ags.iter().map(|a| a.state).collect();
        let messaged = msg_at.get(n).copied().unwrap_or(0) as f64 >= now - ACTIVITY_S;
        let tokens = get(fd, "out_tokens_1h").unwrap_or(&null);
        let alive = match inp.tmux {
            Some(t) => t.contains(n),
            None => get(&live, n).is_some(),
        };
        let row = vec![
            ("name".into(), s(n)),
            ("goal".into(), s(gid)),
            ("goal_title".into(), s(gtitle)),
            (
                "state".into(),
                s(map_state(raw, idle, tokens, blocked, &states, messaged)),
            ),
            (
                "status".into(),
                s(session_status(
                    get(doc, "state").unwrap_or(&null),
                    alive,
                    raw,
                    !states.is_empty(),
                )),
            ),
            ("raw_state".into(), raw.clone()),
            ("idle_min".into(), idle.clone()),
            (
                "ctx_k".into(),
                get(fd, "ctx_k").cloned().unwrap_or(PyValue::Null),
            ),
            ("tokens_1h".into(), tokens.clone()),
            ("summary".into(), s(&one_line(get(doc, "summary"), 200))),
            (
                "agents".into(),
                PyValue::List(ags.iter().map(|a| PyValue::Dict(a.row.clone())).collect()),
            ),
            ("tasks".into(), session_tasks(n, inp.items, &fac)),
        ];
        sessions.push(PyValue::Dict(row));
    }
    let arch = t.time(Stage::ArchCtx, || {
        (inp.architect_ctx)(inp.projects_dir, arch_root)
    })?;
    let mut arch = match arch {
        PyValue::Dict(p) => p,
        other => {
            return Err(format!(
                "architect_ctx returned {}",
                crate::pyval::type_name(&other)
            ));
        }
    };
    let last_write = arch_dir
        .as_deref()
        .map_or(0.0, |d| dir_mtime(inp.projects_dir, d));
    let last_msg = msgs.iter().map(|m| m.0).max().unwrap_or(0) as f64;
    set(
        &mut arch,
        "state",
        s(architect_state(last_write, last_msg, inp.user_state, now)),
    );
    let tail = msgs.len().saturating_sub(200);
    Ok(PyValue::Dict(vec![
        ("generated".into(), s(&crate::classify::alerts::iso(now))),
        ("epoch".into(), int(now as i64)),
        ("window_s".into(), int(WINDOW_S as i64)),
        ("architect".into(), PyValue::Dict(arch)),
        ("sessions".into(), PyValue::List(sessions)),
        (
            "messages".into(),
            PyValue::List(msgs.into_iter().skip(tail).map(|m| m.1).collect()),
        ),
        ("docs".into(), PyValue::List(doc_rows)),
        ("sources".into(), PyValue::Dict(sources)),
    ]))
}
