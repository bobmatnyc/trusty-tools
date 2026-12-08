//! `run_mirror` and the `--only IL_ID` mode of `il_dashboard_sync.py` (#12294, freeze 2b2096bf06).
//!
//! Why: `ilio apply` mirrors the one IL task it changed onto its own items
//! without a whole sync (ar-Ta5@1122); the full sync runs the same mirror.
//! What: [`run_mirror`] applies the mirror plan, one line per write;
//! [`only`] narrows the IL to the one task and the items to those whose `il`
//! names it, mirrors, and prints `il_dashboard_sync --only <id>: items=N errors=M`.
//! Test: `ilsync_goldens_replay_against_the_port` (`only-*`, `full-sync`).

use std::collections::HashMap;

use super::plan::plan_mirror_with_pm;
use super::run::{Cx, log_overwrites};
use super::sync::{Args, line, status, str_list};
use super::{Crash, data, id_of};
use crate::il::Json;

/// Why: the IL is the only writer of an item's pct, note, remaining and tokens.
/// What: `run_mirror(il, items, env, bumped, dry)`: per planned mirror, a
/// `would mirror` line (dry run) or the write and its `mirror <id>: ok|ERROR`
/// line; a written hand edit is logged. Returns the error count.
/// Test: `ilsync_goldens_replay_against_the_port` (`full-sync`, `only-one-task`).
///
/// # Errors
/// A plan or write the script would raise on.
pub(super) fn run_mirror(
    cx: &Cx<'_>,
    il: &Json,
    items: &[Json],
    bumped: &mut HashMap<String, i64>,
    dry: bool,
    override_pm: bool,
    out: &mut String,
) -> Result<usize, Crash> {
    let mut errs = 0usize;
    for (iid, ver, body, over) in plan_mirror_with_pm(il, items, cx.prefix, override_pm)? {
        // IL -> item, one direction: pct, note, remaining, tokens (a hand edit is overwritten and logged).
        // #12294: the logged IL id is the item's own `il` (no `task` fallback).
        let ilid = items
            .iter()
            .find(|x| id_of(x) == iid)
            .map(|x| data(x).get("il").cloned().unwrap_or(Json::Null))
            .unwrap_or_else(|| "".into());
        let fields = str_list(over.iter().map(|o| o.0.as_str()));
        if dry {
            let mut keys: Vec<&str> = body.entries().iter().map(|(k, _)| k.as_str()).collect();
            keys.sort_unstable();
            let edit = if over.is_empty() {
                String::new()
            } else {
                format!(" (overwrites hand edit {fields})")
            };
            line(
                out,
                &format!("would mirror {iid}: {}{edit}", str_list(keys.into_iter())),
            );
            continue;
        }
        let p = cx.mirror_write_with_pm(&iid, ver, &body, bumped, il, 3, override_pm)?;
        errs += usize::from(p.code != 0);
        if p.code == 0 {
            log_overwrites(&iid, &ilid, &over, &cx.mirror_log, &cx.now())?;
        }
        let edit = if !over.is_empty() && p.code == 0 {
            format!(" (overwrote hand edit {fields})")
        } else {
            String::new()
        };
        line(out, &format!("mirror {iid}: {}{edit}", status(&p)));
    }
    Ok(errs)
}

/// Why: see the module doc.
/// What: `main` with `--only IL_ID`: the IL's tasks narrowed to `id`, the
/// items to those whose `il` equals it; no creates, closes, sweeps or token
/// push. Returns exit 1 when a write failed.
/// Test: `ilsync_goldens_replay_against_the_port` (`only-one-task`, `only-write-fails`).
///
/// # Errors
/// As [`run_mirror`].
pub(super) fn only(
    cx: &Cx<'_>,
    a: &Args,
    il: &Json,
    items: &[Json],
    id: &str,
    out: &mut String,
) -> Result<i32, Crash> {
    let is_id = |v: Option<&Json>| v.and_then(Json::as_str) == Some(id);
    let mut one = il.clone();
    let tasks: Vec<Json> = il
        .arr("tasks")
        .iter()
        .filter(|t| is_id(t.get("id")))
        .cloned()
        .collect();
    one.set("tasks", Json::Arr(tasks));
    let mine: Vec<Json> = items
        .iter()
        .filter(|x| is_id(data(x).get("il")))
        .cloned()
        .collect();
    let (mut bumped, dry, pm) = (HashMap::new(), a.dry_run, a.override_pm);
    let errs = run_mirror(cx, &one, &mine, &mut bumped, dry, pm, out)?;
    let tag = if dry { " (dry-run)" } else { "" };
    line(
        out,
        &format!(
            "il_dashboard_sync{tag} --only {id}: items={} errors={errs}",
            mine.len()
        ),
    );
    Ok(i32::from(errs > 0))
}
