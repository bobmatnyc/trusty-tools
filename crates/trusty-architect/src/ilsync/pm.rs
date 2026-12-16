//! The PM-ledger sweep of `il_dashboard_sync.py` (#12294 W3e-3).
//!
//! Why: an open PM question or action that waits on the Architect, or has
//! been open over a day, must reach the owner's dashboard; the PM ledger
//! itself is never written.
//! What: [`pm_stores`] finds `<root>/*/.trusty-mpm/datg` and
//! `<root>/*/*/.trusty-mpm/datg` (and each `datg/<session>/`), skipping the
//! Architect's own repo; [`open_times`] reads each store's `open` events;
//! [`schedule_sessions`] (`local/il-schedule.json`, read first) and
//! [`tm_sessions`] map a ledger or workspace to its tmux session; [`pm_candidates`],
//! [`pm_answered`] plan; [`pm_sweep`] in `run` writes.
//! Test: `test_candidates_by_esc_or_age_and_skips`, `test_cited_id_match_is_exact`,
//! `test_string_opts_and_per_session_stores`, `test_dedupe_is_per_project`,
//! `test_answered_mirror_is_reported_not_written`, `an_unreadable_pm_log_is_an_error_not_old`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{CLOSED_DASH, data, iso_epoch, sv, truthy};
use crate::il::Json;
use crate::pystr::{is_word, strip};

/// An open PM item younger than this waits unless escalated (`PM_AGE_S`).
pub const PM_AGE_S: f64 = 24.0 * 3600.0;

/// One PM store: `(repo dir, repo path under the root, session dir name, datg dir)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    /// The repo directory.
    pub repo: PathBuf,
    /// The repo path relative to the root.
    pub rel: String,
    /// The per-PM session directory name, `None` for the legacy single store.
    pub sess: Option<String>,
    /// The datg directory.
    pub dir: PathBuf,
}

/// `glob(<dir>/*)` names: entries not starting with `.`, directories only when `dirs`.
fn names(dir: &Path, dirs: bool) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| !dirs || e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect()
}

fn sorted_paths(mut v: Vec<PathBuf>) -> Vec<PathBuf> {
    v.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));
    v
}

/// Why: every PM ledger under the root is read; the Architect's own is not.
/// What: `pm_stores(root)`; see the module doc. Paths sort as the script's
/// `sorted(glob(...))` does, by their full text.
/// Test: `test_string_opts_and_per_session_stores`.
pub fn pm_stores(root: &Path) -> Vec<Store> {
    let tail = |p: PathBuf| p.join(".trusty-mpm").join("datg");
    let lvl1: Vec<PathBuf> = names(root, false)
        .into_iter()
        .map(|a| tail(root.join(a)))
        .collect();
    let mut lvl2 = Vec::new();
    for a in names(root, true) {
        for b in names(&root.join(&a), false) {
            lvl2.push(tail(root.join(&a).join(b)));
        }
    }
    let mut out = Vec::new();
    for d in sorted_paths(lvl1).into_iter().chain(sorted_paths(lvl2)) {
        if std::fs::symlink_metadata(&d).is_err() {
            continue;
        }
        let repo = d
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let rel = repo
            .strip_prefix(root)
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_default();
        if rel == "architect" {
            continue;
        }
        if d.join("state.json").exists() {
            out.push(Store {
                repo: repo.clone(),
                rel: rel.clone(),
                sess: None,
                dir: d.clone(),
            });
        }
        let subs: Vec<PathBuf> = names(&d, true)
            .into_iter()
            .map(|s| d.join(s))
            .filter(|s| std::fs::symlink_metadata(s.join("state.json")).is_ok())
            .collect();
        for s in sorted_paths(subs) {
            let sess = s.file_name().map(|n| n.to_string_lossy().into_owned());
            out.push(Store {
                repo: repo.clone(),
                rel: rel.clone(),
                sess,
                dir: s,
            });
        }
    }
    out
}

/// Why: an item's age is the time of its newest `open` event (ids cycle).
/// What: `open_times(datg_dir)`: `{id: epoch}` from every `log*.jsonl` in
/// name order; a line that is not JSON is skipped.
/// #12294: departure: a log that cannot be read is an error (the script
/// skips it, so every item in the store counts as old and is mirrored).
/// Test: `an_unreadable_pm_log_is_an_error_not_old`.
///
/// # Errors
/// The text of the read error.
pub fn open_times(dir: &Path) -> Result<HashMap<String, f64>, String> {
    let mut logs: Vec<PathBuf> = names(dir, false)
        .into_iter()
        .filter(|n| n.starts_with("log") && n.ends_with(".jsonl"))
        .map(|n| dir.join(n))
        .collect();
    logs = sorted_paths(logs);
    let mut out = HashMap::new();
    for p in logs {
        let bytes =
            std::fs::read(&p).map_err(|e| crate::writers::errno_text(&e, &p.to_string_lossy()))?;
        for line in String::from_utf8_lossy(&bytes).split_inclusive('\n') {
            if !line.contains("\"open\"") {
                continue;
            }
            let Ok(d) = Json::parse(line.trim_end_matches(['\n', '\r'])) else {
                continue;
            };
            if sv(&d, "ev") == Some("open")
                && truthy(&d, "id")
                && let (Some(id), Some(t)) = (sv(&d, "id"), iso_epoch(d.get("t")))
            {
                out.insert(id.to_owned(), t);
            }
        }
    }
    Ok(out)
}

/// Why: a mirrored item's title names the PM's tmux session, not just its repo.
/// What: `tm_sessions()`: `{realpath(workspace): tmux name}` from
/// `<TRUSTY_MPM_ROOT or ~/.trusty-mpm>/session-manager/sessions.json`, the
/// most recently active record last (it wins); a workspace more than one
/// session uses is left out (#12294); empty when unreadable.
/// Test: `ilsync_goldens_replay_against_the_port` (`pm-sweep*`).
pub fn tm_sessions(env: &dyn Fn(&str) -> Option<String>) -> HashMap<String, String> {
    let base = env("TRUSTY_MPM_ROOT")
        .filter(|v| !v.is_empty())
        .or_else(|| env("HOME").map(|h| format!("{h}/.trusty-mpm")))
        .unwrap_or_default();
    let mut out = HashMap::new();
    let path = Path::new(&base)
        .join("session-manager")
        .join("sessions.json");
    let Some(doc) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| Json::parse(&t).ok())
    else {
        return out;
    };
    if !matches!(doc, Json::Obj(_)) {
        return out;
    }
    let recs: Vec<&Json> = match doc.get("sessions").filter(|v| v.truthy()) {
        Some(Json::Obj(m)) => m.iter().map(|(_, v)| v).collect(),
        Some(Json::Arr(a)) => a.iter().collect(),
        _ => Vec::new(),
    };
    let mut recs: Vec<&Json> = recs
        .into_iter()
        .filter(|r| matches!(r, Json::Obj(_)))
        .collect();
    recs.sort_by(|a, b| {
        sv(a, "last_activity_at")
            .unwrap_or("")
            .cmp(sv(b, "last_activity_at").unwrap_or(""))
    });
    // #12294: a workspace used by more than one session names none of them (freeze 2b2096bf06).
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    for r in recs {
        let ws = if truthy(r, "workspace_path") {
            r.get("workspace_path")
        } else {
            r.get("cwd")
        };
        if let (Some(Json::Str(ws)), Some(Json::Str(name))) = (ws, r.get("tmux_name")) {
            let real = crate::lifecycle::pyos::realpath(ws);
            seen.entry(real.clone()).or_default().insert(name.clone());
            out.insert(real, name.clone());
        }
    }
    out.retain(|w, _| seen.get(w).is_some_and(|s| s.len() == 1));
    out
}

/// Why: several tm sessions can share one repo and so one PM ledger; only
/// the schedule file records which session owns a ledger (freeze 2b2096bf06).
/// What: `schedule_sessions(path)`: `{realpath(dirname(state_path)): name}`
/// for each object in the file's `sessions` list with a non-empty `name`
/// and `state_path`; empty when the file is missing or not a JSON object.
/// #12294: a `state_path` that is not text is skipped (the script raises).
/// Test: `ilsync_goldens_replay_against_the_port` (`pm-sweep-schedule`).
pub fn schedule_sessions(path: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(doc) = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| Json::parse(&t).ok())
    else {
        return out;
    };
    let Some(Json::Arr(recs)) = doc.get("sessions").filter(|v| v.truthy()) else {
        return out;
    };
    for e in recs {
        if !matches!(e, Json::Obj(_)) || !truthy(e, "name") || !truthy(e, "state_path") {
            continue;
        }
        let (Some(Json::Str(state)), Some(name)) = (e.get("state_path"), e.get("name")) else {
            continue;
        };
        let dir = crate::lifecycle::pyos::dirname(state);
        out.insert(crate::lifecycle::pyos::realpath(&dir), name.py_str());
    }
    out
}

/// `re.search(r"(?<![\w-])" + re.escape(id) + r"(?![\w])", text)`.
pub fn cites(text: &str, id: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let want: Vec<char> = id.chars().collect();
    (0..=chars.len().saturating_sub(want.len()))
        .filter(|&p| chars[p..].starts_with(&want))
        .any(|p| {
            let before = p.checked_sub(1).map(|i| chars[i]);
            let after = chars.get(p + want.len());
            !before.is_some_and(|c| is_word(c) || c == '-') && !after.is_some_and(|c| is_word(*c))
        })
}

/// Why: mirror only what waits on the Architect or has waited over a day, once per project.
/// What: `pm_candidates(pm, items, now, times, project)`: open, unanswered
/// PM questions and actions not already mirrored for this project (by `il`)
/// and not cited by id in a hand-made item; escalated ones at once, others
/// once older than [`PM_AGE_S`] (no open event counts as old).
/// Test: `test_candidates_by_esc_or_age_and_skips`, `test_cited_id_match_is_exact`, `test_dedupe_is_per_project`.
pub fn pm_candidates(
    pm: &Json,
    items: &[Json],
    now: f64,
    times: &HashMap<String, f64>,
    project: Option<&str>,
) -> Vec<(Json, String)> {
    let text = |d: &Json, k: &str| {
        d.get(k)
            .filter(|v| v.truthy())
            .map_or_else(String::new, Json::py_str)
    };
    let cited: Vec<String> = items
        .iter()
        .map(data)
        .filter(|d| !truthy(d, "il"))
        .map(|d| format!("{} {}", text(d, "title"), text(d, "summary")))
        .collect();
    let in_project = |d: &Json| match (project, d.get("projects").filter(|v| v.truthy())) {
        (None, _) | (_, None) => true,
        (Some(p), Some(Json::Arr(a))) => a.iter().any(|x| x.as_str() == Some(p)),
        (Some(p), Some(Json::Str(s))) => s.contains(p),
        (Some(_), Some(_)) => false,
    };
    let have: Vec<&Json> = items
        .iter()
        .map(data)
        .filter(|d| truthy(d, "il") && in_project(d))
        .filter_map(|d| d.get("il"))
        .collect();
    let mut out = Vec::new();
    for i in pm.arr("items") {
        let iid = sv(i, "id").unwrap_or("");
        let answered = !strip(
            &i.get("answer")
                .filter(|v| v.truthy())
                .map_or_else(String::new, Json::py_str),
        )
        .is_empty();
        if !super::is_in(i, "kind", &["question", "action"])
            || sv(i, "status") != Some("open")
            || answered
        {
            continue;
        }
        if have.iter().any(|h| h.as_str() == Some(iid)) || cited.iter().any(|c| cites(c, iid)) {
            continue;
        }
        let t = times.get(iid);
        if sv(i, "esc") == Some("architect") {
            out.push((i.clone(), "esc=architect".to_owned()));
        } else if t.is_none_or(|t| now - t > PM_AGE_S) {
            let why = match t {
                None => "open age unknown".to_owned(),
                Some(t) => format!("open {}h", ((now - t) / 3600.0).floor() as i64),
            };
            out.push((i.clone(), why));
        }
    }
    out
}

/// Why: an answer to a mirrored PM item is relayed by the Architect; the sync only reports it.
/// What: `pm_answered(pm, items)`: `(item, PM id)` for a done or answered
/// dashboard item mirroring a still-open PM item.
/// Test: `test_answered_mirror_is_reported_not_written`.
pub fn pm_answered<'a>(pm: &Json, items: &'a [Json]) -> Vec<(&'a Json, String)> {
    let open: Vec<&str> = pm
        .arr("items")
        .iter()
        .filter(|i| sv(i, "status") == Some("open"))
        .filter_map(|i| sv(i, "id"))
        .collect();
    items
        .iter()
        .filter_map(|it| {
            let d = data(it);
            let il = sv(d, "il").filter(|x| open.contains(x))?;
            super::is_in(d, "status", &CLOSED_DASH).then(|| (it, il.to_owned()))
        })
        .collect()
}

/// What [`pm_sweep`] did: created (or would create), errors, ids that need a proposal.
pub type Swept = (usize, usize, Vec<String>);

/// Why: mirror open PM questions and actions to the dashboard; the PM ledger is never written.
/// What: `pm_sweep(root, items, env, dry_run)`: per store not in the rig's
/// parked projects, `datg show`, the answered report, then one dashboard D
/// or B per candidate (a question with no options is listed as needing a
/// proposal, written to `inbox/sweep-needs-proposal.json` by a real run).
/// Test: `ilsync_goldens_replay_against_the_port` (`pm-sweep*`),
/// `test_sweep_needs_proposal_and_parked`, `an_unreadable_pm_log_is_an_error_not_old`.
///
/// # Errors
/// A child that cannot be started, or a write the script would raise on.
pub fn pm_sweep(
    cx: &super::run::Cx<'_>,
    root: &Path,
    items: &mut Vec<Json>,
    dry_run: bool,
    out: &mut String,
) -> Result<Swept, super::Crash> {
    use super::docs::{dumps, new_pm_decision_with_alerts};
    let now = cx.clock.now_unix();
    let sessions = tm_sessions(cx.env);
    // #12294: the schedule file names a ledger's session first.
    let sched = schedule_sessions(&cx.il_schedule);
    let (mut created, mut errs, mut needs) = (0, 0, Vec::new());
    for s in pm_stores(root) {
        if cx.parked.contains(&s.rel) {
            continue;
        }
        let repo = s.repo.to_string_lossy().into_owned();
        let mut args = vec!["--project", repo.as_str()];
        if let Some(sess) = &s.sess {
            args.extend(["--session", sess.as_str()]);
        }
        args.push("show");
        let p = cx.datg(&args)?;
        if p.code != 0 {
            out.push_str(&format!(
                "pm-sweep {}: show failed: {}\n",
                s.rel,
                super::real_error(&p.stderr)
            ));
            continue;
        }
        let pm = match Json::parse(&p.stdout) {
            Ok(pm) => pm,
            Err(e) => {
                // #12294: departure: reported and counted (the script skips it silently).
                out.push_str(&format!(
                    "pm-sweep {}: show failed: not JSON ({e})\n",
                    s.rel
                ));
                errs += 1;
                continue;
            }
        };
        let base = s
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = s.dir.to_string_lossy();
        let session = s
            .sess
            .clone()
            .or_else(|| sched.get(&crate::lifecycle::pyos::realpath(&dir)).cloned())
            .or_else(|| {
                sessions
                    .get(&crate::lifecycle::pyos::realpath(&repo))
                    .cloned()
            })
            .unwrap_or(base);
        for (it, pid) in pm_answered(&pm, items) {
            let what = super::cut(&super::plan::il_outcome(it), 120);
            out.push_str(&format!(
                "pm-sweep answered {} ({pid}, {session}): {what} -- relay it, PM ledger untouched\n",
                super::id_of(it)
            ));
        }
        let times = match open_times(&s.dir) {
            Ok(t) => t,
            Err(e) => {
                // #12294: departure: an unreadable log fails the store (the script reads every item as old).
                out.push_str(&format!("pm-sweep {}: log unreadable: {e}\n", s.rel));
                errs += 1;
                continue;
            }
        };
        for (i, why) in pm_candidates(&pm, items, now, &times, Some(&s.rel)) {
            let id = i.get("id").map_or_else(String::new, Json::py_str);
            let mut alerts = Vec::new();
            let body = new_pm_decision_with_alerts(&i, &session, &s.rel, &cx.now(), &mut alerts)?;
            // #12294: a cut title or a refused field is reported, as at 2b2096bf06.
            for a in &alerts {
                out.push_str(&format!("pm-sweep ALERT {} {a}\n", s.rel));
            }
            let Some(body) = body else {
                needs.push(id);
                continue;
            };
            let pre = if sv(&body, "kind") == Some("decision") {
                "D"
            } else {
                "B"
            };
            if dry_run {
                let title = super::docs::head(body.get("title").unwrap_or(&Json::Null), 110);
                out.push_str(&format!(
                    "pm-sweep would create {pre} for {id} [{}] ({why}): {title}\n",
                    s.rel
                ));
                created += 1;
                continue;
            }
            let r = cx.db(&[
                "--actor",
                "il-sync",
                "create",
                "items",
                pre,
                "--json",
                &dumps(&body),
            ])?;
            let shown = if r.code == 0 {
                created += 1;
                super::sync::created_id(&r.stdout)?
            } else {
                errs += 1;
                format!("ERROR {}", super::real_error(&r.stderr))
            };
            out.push_str(&format!("pm-sweep create {id}: {shown}\n"));
            items.push(crate::il::json::obj([
                ("id", "new".into()),
                ("version", Json::Int(1)),
                ("data", body),
            ]));
        }
    }
    if !needs.is_empty() {
        out.push_str(&format!(
            "pm-sweep needs_proposal (ask the PM to write options): {}\n",
            needs.join(", ")
        ));
        if !dry_run {
            write_needs(cx, &needs)?;
        }
    }
    Ok((created, errs, needs))
}

/// `json.dump({"at": now_utc(), "needs_proposal": needs}, f, indent=1)`.
fn write_needs(cx: &super::run::Cx<'_>, needs: &[String]) -> Result<(), super::Crash> {
    let path = &cx.needs_path;
    let io = |e: std::io::Error| {
        super::Crash::new(
            "OSError",
            crate::writers::errno_text(&e, &path.to_string_lossy()),
        )
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let doc = crate::il::json::obj([
        ("at", cx.now().into()),
        (
            "needs_proposal",
            Json::Arr(needs.iter().map(|n| n.as_str().into()).collect()),
        ),
    ]);
    std::fs::write(path, crate::ctxwatch::ascii(&doc.dump_pretty())).map_err(io)
}
