//! The edit slots of a kept release: edits `--replace-edited` replaced after
//! the release already kept a copy of the same file (#12406).
//!
//! Why: #12406 — a release keeps one copy per file, the bytes on disk before
//! its first replace, so `tm architect restore` returns the earlier release.
//! A later edit that `--replace-edited` replaces must be kept too, and must
//! never overwrite that copy or an earlier edit.
//! What: each such edit goes to its own slot, `edits/<dest>.<n>` with the
//! lowest free `n`, listed in `edits.tsv` (`dest`, slot, mode, sha256). Bytes
//! already kept for the file (the copy or a slot) are not kept twice.
//! `restore` names each slot and checks its sha; it never writes one back.
//! Test: `an_edit_after_a_deploy_keeps_both_copies_12406`,
//! `two_edits_replaced_in_one_release_are_both_kept_12406`.

use std::path::Path;

use anyhow::{Context, bail};
use trusty_common::atomic_file::write_atomic;

use super::super::Step;
use super::super::seed::refresh::sha256_hex;
use super::{Kept, ROOT, inside};

/// The edit slots' directory inside one release's directory.
const EDITS: &str = "edits";

/// The edit slots' manifest inside one release's directory.
const EDITS_MANIFEST: &str = "edits.tsv";

/// One `edits.tsv` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Slot {
    /// Destination below the Architect directory.
    dest: String,
    /// The slot, below the release directory.
    rel: String,
    /// The edit's permission bits.
    mode: u32,
    /// sha256 of the kept edit.
    sha: String,
}

/// The rows of `root`'s `edits.tsv`; none when it does not exist.
///
/// `Err` on a malformed row or a path outside the release (fail closed).
pub(super) fn read(root: &Path) -> anyhow::Result<Vec<Slot>> {
    let path = root.join(EDITS_MANIFEST);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let mut out = Vec::new();
    for line in text
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let cols: Vec<&str> = line.split('\t').collect();
        let [dest, rel, mode, sha] = cols.as_slice() else {
            bail!("{}: malformed row {line:?}", path.display());
        };
        if !inside(dest) || !inside(rel) || !rel.starts_with(&format!("{EDITS}/")) {
            bail!(
                "{}: {line:?} names a path outside the release",
                path.display()
            );
        }
        let mode = u32::from_str_radix(mode, 8)
            .with_context(|| format!("{}: bad mode in {line:?}", path.display()))?;
        out.push(Slot {
            dest: (*dest).to_owned(),
            rel: (*rel).to_owned(),
            mode,
            sha: (*sha).to_owned(),
        });
    }
    Ok(out)
}

/// Keep the edit `k` in its own slot of the release at `root`, unless the
/// bytes are already kept for its file (`first_sha` is the kept copy's sha).
///
/// Never overwrites a file: the slot is the lowest `n` with no row and no
/// file. Returns the report line, or `None` when nothing was written.
pub(super) fn keep(
    root: &Path,
    version: &str,
    k: &Kept,
    first_sha: &str,
    slots: &mut Vec<Slot>,
) -> anyhow::Result<Option<Step>> {
    let sha = sha256_hex(&k.bytes);
    let mine = || slots.iter().filter(|s| s.dest == k.dest);
    if sha == first_sha || mine().any(|s| s.sha == sha) {
        return Ok(None);
    }
    let rel = (1..)
        .map(|n| format!("{EDITS}/{}.{n}", k.dest))
        .find(|rel| !root.join(rel).exists() && !slots.iter().any(|s| &s.rel == rel))
        .expect("an unbounded range has a free slot");
    let path = root.join(&rel);
    write_atomic(&path, &k.bytes)
        .with_context(|| format!("backup: cannot keep {}", path.display()))?;
    slots.push(Slot {
        dest: k.dest.clone(),
        rel: rel.clone(),
        mode: k.mode,
        sha,
    });
    let path = root.join(EDITS_MANIFEST);
    write_atomic(&path, render(slots).as_bytes())
        .with_context(|| format!("backup: cannot write {}", path.display()))?;
    Ok(Some(Step::Changed(format!(
        "kept the edited {} at {ROOT}/{version}/{rel}",
        k.dest
    ))))
}

/// The `edits.tsv` text: a header, then one row per slot.
fn render(slots: &[Slot]) -> String {
    let mut out = String::from("# dest\tslot\tmode\tsha256 (#12406)\n");
    for s in slots {
        out.push_str(&format!("{}\t{}\t{:o}\t{}\n", s.dest, s.rel, s.mode, s.sha));
    }
    out
}

/// One restore line per slot: where the edit is, or a failure on a bad sha.
pub(super) fn report(root: &Path, slots: &[Slot]) -> Vec<Step> {
    slots
        .iter()
        .map(|s| {
            let path = root.join(&s.rel);
            match std::fs::read(&path) {
                Ok(b) if sha256_hex(&b) == s.sha => Step::Unchanged(format!(
                    "{}: an edit `--replace-edited` replaced is kept at {}; restore does not \
                     write it back",
                    s.dest,
                    path.display()
                )),
                Ok(_) => Step::Failed(format!(
                    "{}: the kept edit {} does not match its sha256",
                    s.dest, s.rel
                )),
                Err(e) => Step::Failed(format!(
                    "{}: cannot read the kept edit {}: {e}",
                    s.dest, s.rel
                )),
            }
        })
        .collect()
}
