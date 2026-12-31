//! `TokenLedger._prune_files`: the bound on the token ledger's file state.
//!
//! Why: the state grew with every transcript ever seen; an
//! entry for a transcript that can add no more rows is dead weight.
//! What: [`prune_files`]. Split from [`super::token_ledger`] for the
//! 500-SLOC cap; the ledger runs it at each discovery.
//! Test: `token_prune_matches_python` (tests/tasks_track_part2.rs).

use std::collections::{BTreeMap, HashSet};

use super::ledger_files::{FileState, num, py_mtime};
use super::token_ledger::HORIZON_S;

/// Why: drop the state of transcripts last written before `cutoff`, and
/// keep a missing one (a project directory moved away and back) until its
/// last seen write time ages out, without its inode, so its return is
/// reread and its counted turns are skipped.
/// What: every entry not in `seen` (this sweep's discovery) is stat'ed. A
/// missing file loses its inode and, with no write time, gets
/// `cutoff + HORIZON_S` (the sweep's time); any other stat error keeps the
/// entry untouched. Entries whose write time is before `cutoff` are
/// removed. True when the state changed.
/// Test: `token_prune_matches_python`.
pub(crate) fn prune_files(
    files: &mut BTreeMap<String, FileState>,
    seen: &HashSet<&str>,
    cutoff: f64,
) -> bool {
    let (mut dead, mut changed) = (Vec::new(), false);
    for (p, st) in files.iter_mut() {
        if seen.contains(p.as_str()) {
            continue;
        }
        let mtime = match std::fs::metadata(p) {
            Ok(m) => py_mtime(&m),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if st.ino.is_some() {
                    st.ino = None;
                    changed = true;
                }
                st.mtime
                    .get_or_insert_with(|| num(cutoff + HORIZON_S as f64))
                    .as_f64()
                    .unwrap_or(0.0)
            }
            Err(_) => continue,
        };
        if mtime < cutoff {
            dead.push(p.clone());
        }
    }
    for p in &dead {
        files.remove(p);
    }
    changed || !dead.is_empty()
}
