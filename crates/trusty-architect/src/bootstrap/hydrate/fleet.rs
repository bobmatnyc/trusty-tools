//! The fleet half of the report: live PM sessions, open D/B items, unread MCP messages.
//!
//! Why: the report names every live PM once, with the IL it writes, and the
//! owner-facing queue; a session or a source that cannot be read is flagged.
//! What: [`live_sessions`] and [`session_il`] read tmux (`list-sessions`,
//! `display` on an exact `=name:` target, nothing sent), [`pm_reports`]
//! reads each IL once per state dir, [`open_db`] / [`dashboard_items`] and
//! [`parse_mcp`] / [`unread_mcp`] read the dashboard and the MCP inbox.
//! Departures: see [`crate::bootstrap`].
//! Test: `hydrate_goldens_replay_against_the_port`, `hydrate_names_a_tmux_that_cannot_run`,
//! `hydrate_refuses_a_failed_dashboard_read`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::il::{il_dir, il_report};
use super::{Cx, TIMEOUT};
use crate::bootstrap::{ChildError, run_child};
use crate::il::Json;
use crate::ilcron::{Crash, list_of, no_get};
use crate::pystr::{collapse_space, is_space, splitlines, strip};
use crate::questions::ExactTarget;

/// `_tmux(args)`: stripped stdout on exit 0, else `""`; `Err` when tmux cannot run.
fn tmux(cx: &Cx<'_>, args: &[&str]) -> Result<String, ChildError> {
    let mut argv = vec!["tmux".to_owned()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    let r = run_child(&argv, None, cx.environ, Some(Duration::from_secs(5)))?;
    Ok(if r.code == 0 {
        strip(&r.stdout).to_owned()
    } else {
        String::new()
    })
}

/// `SESSION_NAME.match(n)`: `tm-` then `[A-Za-z0-9._-]+`.
fn is_pm_name(n: &str) -> bool {
    n.strip_prefix("tm-").is_some_and(|r| {
        !r.is_empty()
            && r.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

/// Why: the PMs to report on.
/// What: `live_sessions()`: `tm-*` tmux sessions, minus `tm-architect*`, sorted.
/// #12290: a tmux that cannot run is an `Err` (the script lists no session).
/// Test: `hydrate_names_a_tmux_that_cannot_run`.
pub(crate) fn live_sessions(cx: &Cx<'_>) -> Result<Vec<String>, ChildError> {
    let out = tmux(cx, &["list-sessions", "-F", "#{session_name}"])?;
    let mut names: Vec<String> = splitlines(&out)
        .into_iter()
        .filter(|n| is_pm_name(n) && !n.starts_with("tm-architect"))
        .map(str::to_owned)
        .collect();
    names.sort();
    Ok(names)
}

/// `session_il(name)`: the state dir of the session's pane path, or `None`.
fn session_il(cx: &Cx<'_>, name: &str) -> Option<PathBuf> {
    let target = ExactTarget::active_window(name);
    let path = tmux(
        cx,
        &[
            "display",
            "-p",
            "-t",
            target.as_target(),
            "#{pane_current_path}",
        ],
    )
    .unwrap_or_default();
    if path.is_empty() {
        None
    } else {
        il_dir(&path, Some(name))
    }
}

/// Why: one report per IL, however many sessions write it.
/// What: `pm_reports(since, now, names)`: resolves each session's state dir
/// in parallel, groups sessions sharing one dir (`a+b`, first-seen order) and
/// reads each group's IL in parallel; a report that raises becomes
/// `{"name", "status": "error", "error": "<Class>: <text>", "changed": false}`.
/// Test: `hydrate_goldens_replay_against_the_port` (`fleet`).
pub(crate) fn pm_reports(cx: &Cx<'_>, since: f64, now: f64, names: &[String]) -> Vec<Json> {
    let found: Vec<Option<PathBuf>> = std::thread::scope(|s| {
        let hs: Vec<_> = names
            .iter()
            .map(|n| s.spawn(move || session_il(cx, n)))
            .collect();
        hs.into_iter().map(|h| h.join().ok().flatten()).collect()
    });
    let mut groups: Vec<(Option<PathBuf>, Vec<&str>)> = Vec::new();
    for (n, d) in names.iter().zip(found) {
        match groups.iter_mut().find(|(k, _)| d.is_some() && *k == d) {
            Some((_, members)) => members.push(n),
            None => groups.push((d, vec![n])),
        }
    }
    std::thread::scope(|s| {
        let hs: Vec<_> = groups
            .iter()
            .map(|(d, members)| {
                let nm = members.join("+");
                s.spawn(move || {
                    il_report(cx, &nm, d.as_deref(), since, now)
                        .unwrap_or_else(|e| crashed(&nm, &e))
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| {
                    crashed("?", &Crash::new("RuntimeError", "report thread panicked"))
                })
            })
            .collect()
    })
}

/// The report of a session whose read raised.
fn crashed(name: &str, e: &Crash) -> Json {
    Json::Obj(vec![
        ("name".into(), name.into()),
        ("status".into(), "error".into()),
        ("error".into(), format!("{}: {}", e.class, e.text).into()),
        ("changed".into(), false.into()),
    ])
}

/// `re.match(r"^[DB][0-9a-z]+$", iid)` (`$` also before one final newline).
fn is_db_id(iid: &str) -> bool {
    let body = iid.strip_suffix('\n').unwrap_or(iid);
    let mut c = body.chars();
    matches!(c.next(), Some('D' | 'B'))
        && !c.as_str().is_empty()
        && c.all(|x| x.is_ascii_digit() || x.is_ascii_lowercase())
}

/// Why: the owner-facing D/B queue.
/// What: `open_db(items)`: rows whose kind is decision/blocker (or, with no
/// kind, whose id is `D…`/`B…`) and whose status is open/interactive, as
/// `{id, kind, title}` sorted by id. `Err` where the script's loop raises.
/// Test: `hydrate_goldens_replay_against_the_port` (`fleet`, `dash-null`).
pub(crate) fn open_db(items: &Json) -> Result<Vec<Json>, Crash> {
    let mut out = Vec::new();
    for it in list_of(Some(items))? {
        if !matches!(it, Json::Obj(_)) {
            return Err(no_get(it));
        }
        let d = match it.get("data").filter(|d| d.truthy()) {
            None => Json::Obj(Vec::new()),
            Some(d @ Json::Obj(_)) => d.clone(),
            Some(d) => return Err(no_get(d)),
        };
        let iid = crate::ctxwatch::py_str(Some(it.get("id").unwrap_or(&Json::Str(String::new()))));
        let kind = d.get("kind").filter(|k| k.truthy());
        let is_db = match kind {
            Some(k) => matches!(k.as_str(), Some("decision" | "blocker")),
            None => is_db_id(&iid),
        };
        let open = matches!(
            d.get("status").and_then(Json::as_str),
            Some("open" | "interactive")
        );
        if is_db && open {
            let kind = kind.cloned().unwrap_or_else(|| {
                Json::Str(iid.chars().next().map(String::from).unwrap_or_default())
            });
            let title = d
                .get("title")
                .filter(|t| t.truthy())
                .or_else(|| d.get("summary").filter(|t| t.truthy()));
            let title = title.map_or(String::new(), |t| crate::ctxwatch::py_str(Some(t)));
            out.push(Json::Obj(vec![
                ("id".into(), iid.into()),
                ("kind".into(), kind),
                ("title".into(), collapse_space(&title).into()),
            ]));
        }
    }
    out.sort_by(|a, b| a.s("id").cmp(b.s("id")));
    Ok(out)
}

/// `dashboard_items()`: `(rows, error text)`; `Err` where `open_db` raises.
/// #12290: a non-zero exit is `dashboard read failed (exit N)` (the script reads stdout anyway).
pub(crate) fn dashboard_items(cx: &Cx<'_>) -> Result<(Vec<Json>, String), Crash> {
    let mut argv = cx.dashboard.clone();
    argv.extend(["list".to_owned(), "items".to_owned()]);
    let r = match run_child(&argv, Some(&cx.repo), cx.environ, Some(TIMEOUT)) {
        Ok(r) => r,
        Err(e) => return Ok((Vec::new(), format!("dashboard read failed ({})", e.class))),
    };
    if r.code != 0 {
        return Ok((
            Vec::new(),
            format!("dashboard read failed (exit {})", r.code),
        ));
    }
    match Json::parse(&r.stdout) {
        Ok(items) => Ok((open_db(&items)?, String::new())),
        Err(_) => Ok((Vec::new(), "dashboard read failed (JSONDecodeError)".into())),
    }
}

/// `parse_mcp(text)`: `architect-mcp.py list --unread` lines as `{id, sender, kind}`.
pub(crate) fn parse_mcp(text: &str) -> Vec<Json> {
    let mut rows = Vec::new();
    for ln in splitlines(text) {
        let p: Vec<&str> = ln
            .split(is_space)
            .filter(|w| !w.is_empty())
            .take(4)
            .collect();
        let hex = p.first().is_some_and(|id| {
            id.len() == 12
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if p.len() >= 4 && hex {
            rows.push(Json::Obj(vec![
                ("id".into(), p[0].into()),
                ("sender".into(), p[2].into()),
                ("kind".into(), p[3].into()),
            ]));
        }
    }
    rows
}

/// `unread_mcp()`: `(rows, error text)`.
pub(crate) fn unread_mcp(cx: &Cx<'_>) -> (Vec<Json>, String) {
    let mut argv = cx.mcp.clone();
    argv.extend(["list".to_owned(), "--unread".to_owned()]);
    match run_child(&argv, Some(&cx.repo), cx.environ, Some(TIMEOUT)) {
        Ok(r) if r.code != 0 => (Vec::new(), format!("mcp list failed (exit {})", r.code)),
        Ok(r) => (parse_mcp(&r.stdout), String::new()),
        Err(e) => (Vec::new(), format!("mcp list failed ({})", e.class)),
    }
}

/// The Architect's own report: its IL under `local/il`.
pub(crate) fn architect_report(cx: &Cx<'_>, since: f64, now: f64) -> Result<Json, Crash> {
    let dir = super::il::sd(&cx.repo.join("local").join("il"));
    il_report(cx, "architect", Some(Path::new(&dir)), since, now)
}
