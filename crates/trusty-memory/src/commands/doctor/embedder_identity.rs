//! Doctor check: each palace's embedder stamp and vector precision (#12271).
//!
//! Why: AC2 and AC3 — a palace whose recorded embedder differs from the
//! running one, has no stamp, or holds vectors of mixed precision must be
//! reported at doctor time.
//! What: one pass over the palace root. Each palace's vector redb is read
//! through an observer copy, so a running daemon keeps its lock. The stamp is
//! compared with the identity this environment configures
//! (`configured_fastembed_identity`), by the rule `IdentityCheck` applies at
//! open. A model or dimension mismatch, a precision mismatch, an unreadable
//! stamp, mixed precision or an unreadable store → `Warn`; otherwise `Pass`.
//! An unstamped palace is listed as "unstamped" and does not warn.
//! Test: embedder_identity_tests.rs — `doctor_reports_identity_status_per_palace`.

use std::path::Path;

use trusty_common::embedder::{EmbedderIdentity, configured_fastembed_identity};

use crate::engine::store::embedder_identity::{IdentityCheck, palace_identity_report};
use crate::engine::store::vector::redb_path_for;

use super::CheckResult;

const LABEL: &str = "embedder identity";

/// `trusty-memory-admin doctor`'s embedder-identity check, on this machine's
/// data dir (mm-T0r: it reads the vector store, so the normal doctor no longer
/// runs it).
pub fn check_embedder_identity() -> CheckResult {
    let data_dir = match trusty_common::resolve_data_dir("trusty-memory") {
        Ok(d) => d,
        Err(e) => return CheckResult::fail(LABEL, format!("could not resolve data dir: {e}")),
    };
    embedder_identity_verdict(
        &crate::resolve_palace_registry_dir(data_dir),
        &configured_fastembed_identity(),
    )
}

/// One palace's status line, and whether it warns.
fn palace_line(name: &str, dir: &Path, active: &EmbedderIdentity) -> Option<(String, bool)> {
    let path = redb_path_for(&dir.join("index.usearch"));
    if !path.is_file() {
        return None;
    }
    let report = match palace_identity_report(&path) {
        Ok(r) => r,
        Err(e) => return Some((format!("{name}: store unreadable ({e:#})"), true)),
    };
    let check = IdentityCheck::compare(report.stamp, Some(active.clone()));
    let mut line = format!("{name}: {}", check.status());
    let mut warn = false;
    match &check {
        IdentityCheck::Mismatch { stored, .. } if check.blocks_vectors() => {
            line.push_str(&format!(
                " [{stored}] (vector recall blocked until rebuilt)"
            ));
            warn = true;
        }
        IdentityCheck::Mismatch { stored, .. } => {
            line.push_str(&format!(" [{stored}] (precision only; recall unchanged)"));
            warn = true;
        }
        IdentityCheck::Unreadable(reason) => {
            line.push_str(&format!(" ({reason})"));
            warn = true;
        }
        IdentityCheck::Match(s) | IdentityCheck::ActiveUnknown(s) => {
            line.push_str(&format!(" [{s}]"));
        }
        IdentityCheck::Unknown => {}
    }
    match &report.census {
        Ok(c) if c.is_mixed() => {
            // #12271: unrecorded rows beside recorded ones cannot be verified.
            let kind = if c.is_unverifiable() {
                " (unverifiable: some rows record no precision)"
            } else {
                ""
            };
            line.push_str(&format!("; MIXED precision{kind}: {}", c.summary()));
            warn = true;
        }
        Ok(c) => line.push_str(&format!("; precision: {}", c.summary())),
        Err(e) => {
            line.push_str(&format!("; precision census failed ({e})"));
            warn = true;
        }
    }
    Some((line, warn))
}

/// The verdict for every palace one level under `root`, against `active`.
///
/// Test: `doctor_reports_identity_status_per_palace`.
pub(super) fn embedder_identity_verdict(root: &Path, active: &EmbedderIdentity) -> CheckResult {
    let Ok(entries) = std::fs::read_dir(root) else {
        return CheckResult::pass(LABEL, format!("no palace root at {}", root.display()));
    };
    let mut dirs: Vec<_> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.join("palace.json").is_file())
        .collect();
    dirs.sort();
    let mut lines = Vec::new();
    let mut warn = false;
    for dir in dirs {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some((line, w)) = palace_line(&name, &dir, active) {
            lines.push(line);
            warn |= w;
        }
    }
    if lines.is_empty() {
        return CheckResult::pass(LABEL, "no palace holds vectors");
    }
    let detail = format!("configured [{active}]; {}", lines.join("; "));
    if warn {
        CheckResult::warn(
            LABEL,
            format!("{detail}. `palace_reembed` with force=true re-embeds and re-stamps a palace"),
        )
    } else {
        CheckResult::pass(LABEL, detail)
    }
}

#[cfg(test)]
#[path = "embedder_identity_tests.rs"]
mod tests;
