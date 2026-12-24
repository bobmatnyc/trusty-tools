//! The `canary` check: an `il` block becomes a dashboard decision, and
//! closing it in the ledger closes it on the dashboard.
//!
//! Why: the il-block apply once did nothing for hours while every unit test
//! passed. This check writes to both stores the way the Stop hook does.
//! What: [`check`] applies a `new: D` block, runs the ledger sync, looks for
//! the open dashboard item, applies a `close:` block, syncs again, looks for
//! the item done, and deletes the dashboard item at the end. The apply is
//! the checkout's own `scripts/ilio.py` in `python3` ([`APPLY_PY`]), as the
//! live Stop hook runs it (`hooks::live_writes`, #12599): that file's
//! dashboard half stays Python by ruling, so a Rust apply here would test a
//! path no live turn takes.
//! Known differences:
//! - the script writes the live stores and has no guard. Here the caller
//!   must name a root, and the canary writes only a checkout-shaped tree of
//!   stores under it, `tasks.db` included (the `confine` module, #13850), so
//!   no run reaches a live store;
//! - the script deletes only an item it has seen open, and drops a failed
//!   delete. Here [`retire`] also looks the item up by its title, and what it
//!   could not delete is in the failure line.
//!
//! Test: `the_canary_writes_nothing_without_a_named_root`,
//! `the_canary_runs_inside_its_root_and_leaves_the_live_stores_alone`,
//! `the_canary_reports_each_broken_step`,
//! `the_canary_item_is_deleted_on_every_path`,
//! `a_failed_canary_delete_is_a_failure_line`, and the `canary-*` recordings.

use std::fs::File;
use std::io::ErrorKind;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::child::{argv, dash_items, head, index, ledger, run, stores, sync};
use super::confine::{Confined, named_root, under};
use super::{Cx, Verdict, panic_text};
use crate::il::Json;
use crate::ilcron::Crash;
use crate::ilsync::{lock_path, lock_within};
use crate::writers::{errno_text, os_class};

/// The start of every canary title; the dashboard hides items that carry it.
const TITLE: &str = "selftest canary";
const DETAIL: &str = "This is a runtime selftest canary. The selftest creates this throwaway decision to prove the il block to dashboard round trip works. It is closed and retired in the same run and needs no answer.";
const OPTIONS: &str = "\"Accept :: Nothing to do, the canary closes itself.\"*|\"Ignore :: Nothing to do either, the canary is retired.\"";

/// `ilio.apply_block(block, il)`. What it prints is kept; what it raises
/// follows as NUL, the class, NUL, the text, with exit 1.
const APPLY_PY: &str = "import sys\nsys.path.insert(0, sys.argv[1])\ntry:\n    import ilio\n    ilio.apply_block(sys.stdin.read(), sys.argv[2])\nexcept Exception as e:\n    sys.stdout.write(chr(0) + type(e).__name__ + chr(0) + str(e))\n    sys.exit(1)\n";

/// `_apply(c, block)`: what the apply prints is the selftest's own output,
/// since the script runs it in process.
fn apply(cx: &Cx<'_>, block: &str) -> Result<(), Crash> {
    let python = [cx.o.commands.python.clone()];
    let scripts = cx.o.checkout.join("scripts");
    let cmd = argv(
        &python,
        &[
            "-I",
            "-B",
            "-c",
            APPLY_PY,
            &scripts.to_string_lossy(),
            &cx.il.to_string_lossy(),
        ],
    );
    let root = [(
        "DASHBOARD_ROOT",
        cx.dash_root.to_string_lossy().into_owned(),
    )];
    let done = run(cx, &cmd, &root, Some(block), cx.o.limits.child)?;
    let mut parts = done.stdout.splitn(3, '\0');
    cx.out.borrow_mut().push_str(parts.next().unwrap_or(""));
    cx.err.borrow_mut().push_str(&done.stderr);
    match (done.code, parts.next(), parts.next()) {
        (0, None, _) => Ok(()),
        (_, Some(class), Some(text)) => Err(Crash::new(class, text)),
        (code, ..) => Err(Crash::new(
            "RuntimeError",
            format!("the il block apply exited {code}"),
        )),
    }
}

/// `d["data"].get(key)` as a string.
fn data<'a>(item: &'a Json, key: &str) -> Result<Option<&'a str>, Crash> {
    Ok(index(item, "data")?.get(key).and_then(Json::as_str))
}

/// The first dashboard item whose `data[title]` is `title`.
fn titled(items: &[Json], title: &str) -> Result<Option<Json>, Crash> {
    for it in items {
        if data(it, "title")? == Some(title) {
            return Ok(Some(it.clone()));
        }
    }
    Ok(None)
}

/// `x["id"]` as text.
fn id(v: &Json) -> Result<String, Crash> {
    Ok(index(v, "id")?.py_str())
}

/// Why: the canary's children get their own `TMPDIR`, so the sync child's lock
/// is not the one another sync of the store takes; two syncs at once can
/// create one item twice.
/// What: `_sync(c)` with the canary's `tasks.db` (#13850), while this process
/// holds the store's lock file, opened and never made (no file: no other
/// sync has run). Held by another run for the child limit: not run, as the
/// script's sync skips.
/// Test: `the_canary_sync_waits_for_its_store_lock`.
fn synced(cx: &Cx<'_>) -> Result<(), Crash> {
    let path = lock_path(&cx.dash_root.to_string_lossy(), cx.o.env);
    let held = match File::open(&path) {
        Ok(f) => match lock_within(f, cx.o.limits.child) {
            Some(f) => Some(f),
            None => return Ok(()),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            let text = errno_text(&e, &path.to_string_lossy());
            return Err(Crash::new(os_class(&e), text));
        }
    };
    // The script reads no result of the two syncs: the dashboard shows it.
    // #13850: the sync's default `tasks.db` is the live one.
    let db = cx.tasks_db.to_string_lossy();
    sync(cx, &["--tasks-db", &db])?;
    drop(held);
    Ok(())
}

/// The round trip; `dash_id` is set as soon as the dashboard item is known,
/// so the caller deletes it whatever happens after.
fn round_trip(cx: &Cx<'_>, title: &str, dash_id: &mut Option<String>) -> Verdict {
    let prefix = cx.o.prefix;
    apply(
        cx,
        &format!(
            "```il\nnew: D \"{title}\" goal {prefix}G01 detail=\"{DETAIL}\" opts {OPTIONS}\n```\n"
        ),
    )?;
    let il = ledger(cx)?;
    let made = index(&il, "items")?
        .as_arr()
        .unwrap_or_default()
        .iter()
        .find(|i| i.get("title").and_then(Json::as_str) == Some(title));
    let Some(made) = made else {
        return Ok(Some(
            "canary: the applied il block created no IL item".to_owned(),
        ));
    };
    let ilid = id(made)?;
    synced(cx)?;
    let item = match titled(&dash_items(cx)?, title)? {
        Some(d) if data(&d, "status")? == Some("open") => id(&d)?,
        _ => {
            return Ok(Some(format!(
                "canary: no open dashboard D item for {ilid} after apply + sync"
            )));
        }
    };
    *dash_id = Some(item.clone());
    apply(
        cx,
        &format!("```il\nclose: {ilid}\nevidence: selftest\n```\n"),
    )?;
    synced(cx)?;
    for d in dash_items(cx)? {
        if id(&d)? == item {
            if data(&d, "status")? == Some("done") {
                return Ok(None);
            }
            break;
        }
    }
    Ok(Some(format!(
        "canary: dashboard item {item} did not go done after the IL close + sync"
    )))
}

/// Deletes the canary's dashboard item: `item`, or, when the round trip ended
/// before it knew one, the item with the canary's title. `Ok(Some(why))` when
/// it may still be there; `Err` when the delete could not run, which the
/// script raises too.
fn retire(cx: &Cx<'_>, title: &str, item: Option<String>) -> Result<Option<String>, Crash> {
    let found = match item {
        Some(d) => Ok(Some(d)),
        None => dash_items(cx)
            .and_then(|all| titled(&all, title))
            .and_then(|d| d.as_ref().map(id).transpose()),
    };
    let item = match found {
        Ok(Some(d)) => d,
        Ok(None) => return Ok(None),
        Err(e) => {
            return Ok(Some(format!(
                "the dashboard was not searched for the canary item: {e}"
            )));
        }
    };
    let del = ["--actor", "selftest", "delete", "items", item.as_str()];
    let cmd = argv(&cx.o.commands.dashboard_db, &del);
    let done = run(cx, &cmd, &stores(cx), None, cx.o.limits.child)?;
    Ok((done.code != 0).then(|| {
        let why = head(&done.stderr, 120);
        format!("dashboard item {item} was not deleted: {why}")
    }))
}

/// Why: a canary item left on the dashboard is a decision the owner sees.
/// What: the script's `try` / `finally`: `trip`, then `delete` with the item
/// `trip` named, after a verdict, a raise or a panic alike. What `delete`
/// reports joins the failure line, or is one; what it raises replaces it.
/// Test: `the_delete_runs_after_a_verdict_a_raise_and_a_panic`.
fn with_cleanup(
    trip: impl FnOnce(&mut Option<String>) -> Verdict,
    delete: impl FnOnce(Option<String>) -> Result<Option<String>, Crash>,
) -> Verdict {
    let mut item = None;
    let verdict = match catch_unwind(AssertUnwindSafe(|| trip(&mut item))) {
        Ok(v) => v.unwrap_or_else(|e| Some(format!("canary: {e}"))),
        Err(p) => Some(format!(
            "canary: check crashed: panic: {}",
            panic_text(p.as_ref())
        )),
    };
    Ok(match (verdict, delete(item)?) {
        (verdict, None) => verdict,
        (None, Some(left)) => Some(format!("canary: {left}")),
        (Some(line), Some(left)) => Some(format!("{line}; {left}")),
    })
}

/// `check_canary(c)`, behind [`named_root`], on the stores under the root
/// (#13850). What the apply printed joins this run's output.
pub(super) fn check(cx: &Cx<'_>) -> Verdict {
    let root = match named_root(cx) {
        Ok(root) => root,
        Err(line) => return Ok(Some(line)),
    };
    let canary = under(cx, &root);
    let verdict = canary_run(&canary, &root);
    cx.out.borrow_mut().push_str(&canary.out.take());
    cx.err.borrow_mut().push_str(&canary.err.take());
    verdict
}

/// The round trip and its cleanup in the confined environment.
fn canary_run(cx: &Cx<'_>, root: &std::path::Path) -> Verdict {
    let _confined = Confined::new(cx, root)?;
    let title = format!("{TITLE} {}", cx.now as i64);
    with_cleanup(
        |item| round_trip(cx, &title, item),
        |item| retire(cx, &title, item),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_delete_runs_after_a_verdict_a_raise_and_a_panic() {
        type Trip = fn(&mut Option<String>) -> Verdict;
        let crash = || Crash::new("ValueError", "bad");
        let trips: [(Trip, Option<&str>); 4] = [
            (|_| Ok(None), None),
            (|_| Ok(Some("canary: no".to_owned())), Some("canary: no")),
            (
                |_| Err(Crash::new("ValueError", "bad")),
                Some("canary: ValueError: bad"),
            ),
            (
                |_| panic!("boom {}", 1),
                Some("canary: check crashed: panic: boom 1"),
            ),
        ];
        for (trip, line) in trips {
            let run = |left: Result<Option<String>, Crash>| {
                let mut asked = None;
                let verdict = with_cleanup(
                    |item| {
                        *item = Some("D01".to_owned());
                        trip(item)
                    },
                    |item| {
                        asked = item;
                        left
                    },
                );
                assert_eq!(asked.as_deref(), Some("D01"), "{line:?}");
                verdict
            };
            assert_eq!(run(Ok(None)), Ok(line.map(str::to_owned)));
            let left = line.map_or("canary: left".to_owned(), |l| format!("{l}; left"));
            assert_eq!(run(Ok(Some("left".to_owned()))), Ok(Some(left)));
            assert_eq!(run(Err(crash())), Err(crash()));
        }
    }
}
