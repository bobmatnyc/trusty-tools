//! The steering sweep of `il_dashboard_sync.py` (#12294 W3e-3).
//!
//! #12294: moved out of `sync.rs` unchanged, to keep that file under the line cap.
//!
//! Why: an answered D/A that names a task becomes a line in that task's
//! Steering log, through the dashboard's own command line.
//! What: [`steering`], `task_steer.sweep_answers` as the sync runs it.
//! Test: `ilsync_goldens_replay_against_the_port` (`full-sync`, `write-failures`).

use super::docs::dumps;
use super::run::Cx;
use super::sync::line;
use super::{cut, data, id_of};
use crate::il::Json;
use crate::il::json::obj;
use crate::pystr::strip;
use crate::tasks::track::steer;

fn steer_items(items: &[Json]) -> Vec<steer::Item> {
    items
        .iter()
        .map(|it| steer::Item {
            id: id_of(it),
            version: it.get("version").and_then(Json::as_i64).unwrap_or(0),
            data: data(it).clone(),
        })
        .collect()
}

/// Why: an answered D/A that names a task becomes a line in that task's Steering log.
/// What: `task_steer.sweep_answers(items, env, dry_run)` with the owner's
/// name from config: per answer, re-list the items, append the entry pinned
/// to the task item's version (the patch on stdin, #12294), then stamp the
/// answered item once. A failure
/// is printed to stderr and never fails the sync, as in the script.
/// Test: `ilsync_goldens_replay_against_the_port` (`full-sync`, `write-failures`).
pub(super) fn steering(cx: &Cx<'_>, items: &[Json], dry: bool, out: &mut String, err: &mut String) {
    let listed = steer_items(items);
    for (iid, ver, r, text) in steer::plan_answers(&listed, &cx.owner) {
        if steer::find_task(&listed, &r).is_none() {
            continue;
        }
        if dry {
            line(
                out,
                &format!("would log steering on {r}: {}", cut(&text, 80)),
            );
            continue;
        }
        let fresh = match cx.steer_db(&["list", "items"], None) {
            Err(e) => Err(e.to_string()),
            Ok(p) if p.code != 0 => {
                let why = if p.stderr.is_empty() {
                    &p.stdout
                } else {
                    &p.stderr
                };
                Err(format!("RuntimeError: {}", cut(strip(why), 200)))
            }
            Ok(p) => match Json::parse(&p.stdout) {
                Ok(Json::Arr(a)) => Ok(steer_items(&a)),
                Ok(_) => Err("TypeError: the item list is not a list".to_owned()),
                Err(e) => Err(format!("JSONDecodeError: {e}")),
            },
        };
        let fresh = match fresh {
            Ok(f) => f,
            Err(e) => {
                line(err, &format!("task_steer: sweep: {e}"));
                break;
            }
        };
        let ok = match steer::plan_append(&fresh, &r, &text, &cx.owner, &cx.now()) {
            None => false,
            Some(w) => {
                let (v, body) = (w.if_version.to_string(), dumps(&w.patch));
                // #12294: at 2b2096bf06 the patch goes on stdin (`--json -`), never in argv.
                match cx.steer_db(
                    &["update", "items", &w.id, "--json", "-", "--if-version", &v],
                    Some(&body),
                ) {
                    Err(e) => {
                        line(err, &format!("task_steer: {e}"));
                        false
                    }
                    Ok(p) => {
                        if p.code != 0 {
                            let why = if p.stderr.is_empty() {
                                &p.stdout
                            } else {
                                &p.stderr
                            };
                            // #12294: the freeze names the task the line was not written for.
                            line(
                                err,
                                &format!(
                                    "task_steer: steering line not written for {r}: {}",
                                    cut(strip(why), 200)
                                ),
                            );
                        }
                        p.code == 0
                    }
                }
            }
        };
        if ok {
            let stamp = dumps(&obj([("steer_logged_at", cx.now().into())]));
            if let Err(e) = cx.steer_db(
                &[
                    "update",
                    "items",
                    &iid,
                    "--json",
                    &stamp,
                    "--if-version",
                    &ver.to_string(),
                ],
                None,
            ) {
                line(err, &format!("task_steer: sweep: {e}"));
                break;
            }
        }
    }
}
