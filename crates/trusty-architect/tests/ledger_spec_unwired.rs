//! #12298: no live entry point reaches the `ledger_spec_check.py` port.
//!
//! Why: the Architect still runs `scripts/ledger_spec_check.py`; the port is
//! a parity candidate only. It has no binary: a new `src/bin` target must
//! also join the installer's and the release workflow's binary lists, which
//! is outside this slice.
//! What: walks every file under `src/` (binaries in `bin/`, the daemon in
//! `sched/` and `poller/`, `hooks/`, embedded assets) and fails on any file
//! outside `src/ledger_spec/` whose non-test text (before its first
//! `#[cfg(test)]`, full-line `//` comments dropped) names `ledger_spec`;
//! `lib.rs`, read whole, may only declare the module, once. No caller is allowed, the
//! binary the plan names included. Remove this test when the port is wired.
//! Test: `ledger_spec_is_unreachable_from_live_entry_points`.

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
fn ledger_spec_is_unreachable_from_live_entry_points() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let port = src.join("ledger_spec");
    let decl = src.join("lib.rs");
    assert!(
        port.join("mod.rs").is_file(),
        "the port lives at src/ledger_spec/"
    );
    for live in ["bin", "sched", "poller", "hooks"] {
        assert!(src.join(live).is_dir(), "the walk covers src/{live}");
    }
    assert!(
        !src.join("bin")
            .join("trusty-architect-ledger-spec-check.rs")
            .exists(),
        "the port has no binary in this slice"
    );
    let mut files = Vec::new();
    files_under(&src, &mut files);
    assert!(files.len() > 50, "the walk found the sources");
    let offenders: Vec<String> = files
        .iter()
        .filter(|p| !p.starts_with(&port))
        .filter(|p| {
            // #12298: an unreadable source fails the guard, never passes it.
            let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            let text = String::from_utf8_lossy(&bytes);
            // lib.rs gates a test module above its declarations, so it is read whole.
            let code: &str = if **p == decl {
                &text
            } else {
                text.split("#[cfg(test)]").next().unwrap_or_default()
            };
            let mut t: String = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            if **p == decl {
                assert_eq!(
                    t.matches("pub mod ledger_spec;").count(),
                    1,
                    "lib.rs declares the port once"
                );
                t = t.replacen("pub mod ledger_spec;", "", 1);
            }
            t.contains("ledger_spec")
        })
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "live callers of the ledger_spec port (#12298): {offenders:?}"
    );
}
