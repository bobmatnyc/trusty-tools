//! #12301: no live entry point reaches the `auto_sleep` port before the poller flip.
//!
//! Why: the poller still runs the Architect's `auto_sleep.py`; the port is a
//! parity candidate only, and two writers of `meta/settings` in one cycle would
//! set the owner asleep twice.
//! What: walks every file under `src/` (binaries in `bin/`, the daemon in
//! `sched/` and `poller/`, `hooks/`, embedded assets) and fails on any file
//! other than `src/poller/auto_sleep.rs` whose non-test text (before its first
//! `#[cfg(test)]`, full-line `//` comments dropped) names `auto_sleep` or
//! `AutoSleep`; `poller/mod.rs` may only declare the module.
//! Remove this test at the poller flip.
//! Test: `auto_sleep_is_unreachable_from_live_entry_points`.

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
fn auto_sleep_is_unreachable_from_live_entry_points() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let port = src.join("poller").join("auto_sleep.rs");
    let decl = src.join("poller").join("mod.rs");
    assert!(port.is_file(), "the port lives at src/poller/auto_sleep.rs");
    for live in ["bin", "sched", "poller", "hooks"] {
        assert!(src.join(live).is_dir(), "the walk covers src/{live}");
    }
    let mut files = Vec::new();
    files_under(&src, &mut files);
    assert!(files.len() > 50, "the walk found the sources");
    let offenders: Vec<String> = files
        .iter()
        .filter(|p| **p != port)
        .filter(|p| {
            // #12301: an unreadable source fails the guard, never passes it.
            let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            let text = String::from_utf8_lossy(&bytes);
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            let mut t: String = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            if **p == decl {
                assert_eq!(
                    t.matches("pub mod auto_sleep;").count(),
                    1,
                    "poller/mod.rs declares the port once"
                );
                t = t.replacen("pub mod auto_sleep;", "", 1);
            }
            t.contains("auto_sleep") || t.contains("AutoSleep")
        })
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "live callers of the auto_sleep port before the poller flip (#12301): {offenders:?}"
    );
}
