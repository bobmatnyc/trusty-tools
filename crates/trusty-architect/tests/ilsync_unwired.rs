//! #12294 W3e-3: no live entry point reaches the il_dashboard_sync port except the W3e close call.
//!
//! Why: `ilsync` writes the live IL (`track::reconcile::push_at`) and the
//! dashboard, and the shadow writer guard
//! (`shadow_writers_are_unreachable_from_entry_points`) allows `src/ilsync/`
//! only while nothing live reaches it. The poller still spawns
//! `il_dashboard_sync.py`; the port's one way in is its own verb,
//! `trusty-architect-il-jobs il-dashboard-sync`, which no poller, schedule,
//! hook or daemon names. W3e (#12294) sanctioned one live path: the dashboard
//! close after a ledger close, [`SANCTIONED_CALL`] in `il/ilio/cli.rs` (`ilio
//! apply`) and `il/cli_verbs.rs` (`datg close`/`update`/`batch`).
//! What: walks every file under `src/` (Rust and embedded assets: CLI
//! dispatch in `bin/`, the daemon in `sched/` and `poller/`, `hooks/`) and
//! fails on any file outside `src/ilsync/` and the il-jobs binary whose
//! non-test text (before its first `#[cfg(test)]`) names `ilsync` or the
//! verb `il-dashboard-sync`; `lib.rs` may only declare the module. In each
//! file of [`SANCTIONED`] exactly one of its own text is removed first (and must be
//! there), so any other mention of ilsync in them, `run` or `sync` included, still fails.
//! Remove this test with the guard's allow entry at the full cutover.
//! Test: `ilsync_is_unreachable_from_live_entry_points`,
//! `a_sanctioned_file_may_not_name_ilsync_again`.

use std::path::{Path, PathBuf};

/// The one ilsync entry W3e (#12294) let live code call: the dashboard close.
const SANCTIONED_CALL: &str = "crate::ilsync::close::close_from_env(";
/// The files that may name ilsync, relative to `src/`, each with its one allowed text.
const SANCTIONED: [(&str, &str); 4] = [
    // `ilio apply` and the `datg` close verbs.
    ("il/ilio/cli.rs", SANCTIONED_CALL),
    ("il/cli_verbs.rs", SANCTIONED_CALL),
    // #12087: the canary, behind its named root, locks an existing lock file; neither opens a store.
    (
        "runtime_selftest/canary.rs",
        "use crate::ilsync::{lock_path, lock_within};",
    ),
    // #12087: pure functions over JSON the inbox check has already read; they open no store.
    (
        "runtime_selftest/checks.rs",
        "use crate::ilsync::{id_of, plan::plan_items};",
    ),
];

/// Whether `text` names ilsync or its verb once `own`, its sanctioned text, is removed.
fn names_ilsync(text: &str, own: Option<&str>) -> bool {
    let t = own.map_or_else(|| text.to_owned(), |o| text.replacen(o, "", 1));
    t.contains("ilsync") || t.contains("il-dashboard-sync")
}

#[test]
fn a_sanctioned_file_may_not_name_ilsync_again() {
    for (file, own) in SANCTIONED {
        assert!(!names_ilsync(own, Some(own)), "{file}: its own text");
        assert!(names_ilsync(own, None), "{own}: in any other file");
        for more in [
            own,
            "crate::ilsync::cli::run(&args, &deps);",
            "use crate::ilsync::sync::sync;",
            "use crate::{ilsync as s};",
            "argv(me, &[\"il-dashboard-sync\"]);",
        ] {
            let text = format!("{own}\n{more}");
            assert!(names_ilsync(&text, Some(own)), "{file}: {more}");
        }
    }
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files_under(&p, out);
        } else {
            out.push(p);
        }
    }
}

#[test]
fn ilsync_is_unreachable_from_live_entry_points() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let port = src.join("ilsync");
    let port_bin = src.join("bin").join("trusty-architect-il-jobs.rs");
    let lib = src.join("lib.rs");
    for live in ["bin", "sched", "poller", "hooks"] {
        assert!(src.join(live).is_dir(), "the walk covers src/{live}");
    }
    let mut files = Vec::new();
    files_under(&src, &mut files);
    assert!(files.len() > 50, "the walk found the sources");
    let offenders: Vec<String> = files
        .iter()
        .filter(|p| !p.starts_with(&port) && **p != port_bin)
        .filter(|p| {
            // #12294: an unreadable source fails the guard, never passes it.
            let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            let text = String::from_utf8_lossy(&bytes);
            // Test code is no entry point: the guard's allow entry names ilsync.
            let mut t = text
                .split("#[cfg(test)]")
                .next()
                .unwrap_or_default()
                .to_owned();
            if **p == lib {
                t = t.replacen("pub mod ilsync;", "", 1);
            }
            // #12294, #12087: exactly one sanctioned text per file; nothing else of ilsync.
            let own = SANCTIONED.iter().find(|(f, _)| **p == src.join(f));
            if let Some((_, text)) = own {
                assert_eq!(
                    t.matches(text).count(),
                    1,
                    "{} holds `{text}` once",
                    p.display()
                );
            }
            names_ilsync(&t, own.map(|(_, text)| *text))
        })
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "live callers of ilsync beyond the sanctioned texts {SANCTIONED:?}: {offenders:?}"
    );
}
