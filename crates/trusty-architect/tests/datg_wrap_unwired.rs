//! #12298: no live entry point reaches the `datg-hook.sh` wrapper port before the hook flip.
//!
//! Why: the Architect's hooks still run `scripts/datg-hook.sh`; the port is a
//! parity candidate only, and two wrappers on one event would print the
//! SessionStart context twice and write the spill file twice.
//! What: walks every file under `src/` (binaries in `bin/`, the daemon in
//! `sched/` and `poller/`, `hooks/` with its router and rules, embedded
//! assets) and fails on any file other than `src/hooks/datg_wrap.rs` whose
//! non-test text (before its first `#[cfg(test)]`, full-line `//` comments
//! dropped) names `datg_wrap`; `hooks/mod.rs` may only declare the module.
//! Remove this test at the hook flip.
//! Test: `datg_wrap_is_unreachable_from_live_entry_points`.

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
fn datg_wrap_is_unreachable_from_live_entry_points() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let port = src.join("hooks").join("datg_wrap.rs");
    let decl = src.join("hooks").join("mod.rs");
    assert!(port.is_file(), "the port lives at src/hooks/datg_wrap.rs");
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
            // #12298: an unreadable source fails the guard, never passes it.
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
                    t.matches("pub mod datg_wrap;").count(),
                    1,
                    "hooks/mod.rs declares the port once"
                );
                t = t.replacen("pub mod datg_wrap;", "", 1);
            }
            t.contains("datg_wrap")
        })
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "live callers of the datg_wrap port before the hook flip (#12298): {offenders:?}"
    );
}
