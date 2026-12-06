//! #12294 W3e-3: no live entry point reaches the il_dashboard_sync port before the W3e cutover.
//!
//! Why: `ilsync` writes the live IL (`track::reconcile::push_at`) and the
//! dashboard, and the shadow writer guard
//! (`shadow_writers_are_unreachable_from_entry_points`) allows `src/ilsync/`
//! only while nothing live reaches it. The poller still spawns
//! `il_dashboard_sync.py`; the port's one way in is its own verb,
//! `trusty-architect-il-jobs il-dashboard-sync`, which no poller, schedule,
//! hook or daemon names.
//! What: walks every file under `src/` (Rust and embedded assets: CLI
//! dispatch in `bin/`, the daemon in `sched/` and `poller/`, `hooks/`) and
//! fails on any file outside `src/ilsync/` and the il-jobs binary whose
//! non-test text (before its first `#[cfg(test)]`) names `ilsync` or the
//! verb `il-dashboard-sync`; `lib.rs` may only declare the module.
//! Remove this test with the guard's allow entry at the cutover.
//! Test: `ilsync_is_unreachable_from_live_entry_points`.

use std::path::{Path, PathBuf};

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
            t.contains("ilsync") || t.contains("il-dashboard-sync")
        })
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "live callers of ilsync before the W3e cutover (#12294): {offenders:?}"
    );
}
