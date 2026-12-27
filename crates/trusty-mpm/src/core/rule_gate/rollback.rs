//! An exact rollback: back to the one previous version the pin names.
//!
//! Why: that version was pinned and approved directly before the present one,
//! so its return needs no new approval. Anything else does.
//! What: [`judge`] runs when the policy folder holds the previous version's
//! ruleset. It compares every protected file of the candidate with that
//! commit. [`explain`] adds one line to a refusal under the present ruleset.
//! Test: this file's unit tests; `tests/rule_gate_exact.rs`.

use std::collections::{BTreeMap, BTreeSet};

use super::CheckRequest;
use super::changes::{self, Surfaces, TreeFile};
use super::error::{GateError, refuse, refuse_all};
use super::git::Repo;
use super::pin::{Pin, Previous};
use super::record::RollbackNote;
use super::register;
use super::signature::{APPROVAL_FILE, read_if_present};

/// Accept a candidate whose protected files are those of `previous`.
///
/// What: `old` and `new` are the trees of the pinned baseline and of the
/// candidate, which descends from it. Returns the previous version's files, to
/// run and compare, with the note for the record. An approval in the policy
/// folder is refused, because it would not be judged.
/// Test: `an_exact_rollback_passes_and_says_so`,
/// `anything_but_the_exact_previous_version_is_refused`,
/// `an_approval_beside_a_rollback_is_not_ignored`,
/// `a_previous_version_with_an_unnamed_path_is_refused`.
pub fn judge(
    request: &CheckRequest,
    repo: &Repo,
    pin: &Pin,
    previous: &Previous,
    surfaces: &Surfaces,
    [old, new]: [&[TreeFile]; 2],
) -> Result<(Vec<TreeFile>, RollbackNote), GateError> {
    if read_if_present(&request.policy.join(APPROVAL_FILE))?.is_some() {
        return Err(refuse(
            8,
            format!("{APPROVAL_FILE} is present, but a rollback takes no approval: remove it"),
        ));
    }
    let tree = changes::tree_files(repo, surfaces, &previous.commit)?;
    changes::refuse_spellings(surfaces, [&tree, new])?;
    register::read("previous version", pin, surfaces, &tree)?;
    if let Some(what) = difference(&tree, new) {
        return Err(refuse(8, not_exact(previous, &what)));
    }
    let from = register::read("baseline", pin, surfaces, old)?;
    let to = register::read("candidate", pin, surfaces, new)?;
    let note = RollbackNote {
        previous: previous.commit.clone(),
        tell_approver: pin.approver.clone(),
        changes: register::differences(&from, &to, &pin.register),
    };
    Ok((tree, note))
}

fn not_exact(previous: &Previous, what: &str) -> String {
    format!(
        "not an exact rollback to the previous version {}: {what}; \
         any other change needs the present ruleset and an approval",
        previous.commit
    )
}

/// `error` with one more line when check 7 or 8 refused: whether `new` is the
/// previous version.
///
/// What: never turns a refusal into anything else. A previous version that
/// cannot be read is named in that line.
/// Test: `a_partial_rollback_needs_an_approval`,
/// `a_rollback_needs_the_previous_ruleset_and_the_entry_in_the_pin`.
pub fn explain(
    error: GateError,
    repo: &Repo,
    previous: &Previous,
    surfaces: &Surfaces,
    new: &[TreeFile],
) -> GateError {
    let refusal = match error {
        GateError::Refused(refusal) if matches!(refusal.check, 7 | 8) => refusal,
        other => return other,
    };
    let commit = &previous.commit;
    let line = match changes::tree_files(repo, surfaces, commit) {
        Err(e) => format!("cannot compare with the previous version {commit}: {e}"),
        Ok(tree) => match difference(&tree, new) {
            Some(what) => not_exact(previous, &what),
            None => format!(
                "this is an exact rollback to the previous version {commit}: \
                 check it with the rules.toml of that version (sha256 {})",
                previous.ruleset
            ),
        },
    };
    let mut findings = refusal.findings;
    findings.push(line);
    refuse_all(refusal.check, findings)
}

/// The first protected path whose presence, mode or bytes differ, and how many
/// more do; `None` when all are the same.
///
/// What: the register is a protected file too, so versions, scopes and file
/// lists are compared with it. A path no surface names counts as protected.
/// Test: `every_difference_of_a_protected_file_counts`.
fn difference(was: &[TreeFile], is: &[TreeFile]) -> Option<String> {
    fn protected(tree: &[TreeFile]) -> BTreeMap<&str, (&str, &[u8])> {
        tree.iter()
            .filter(|file| !file.exempt)
            .map(|file| {
                let content = (file.mode.as_str(), file.bytes.as_slice());
                (file.path.as_str(), content)
            })
            .collect()
    }
    let (was, is) = (protected(was), protected(is));
    let paths: BTreeSet<&str> = was.keys().chain(is.keys()).copied().collect();
    let mut differing = paths
        .into_iter()
        .filter(|path| was.get(path) != is.get(path));
    let path = differing.next()?;
    let what = match (was.get(path), is.get(path)) {
        (None, _) => "is not in it".to_owned(),
        (_, None) => "is missing".to_owned(),
        (Some((old, _)), Some((new, _))) if old != new => format!("has mode {new}, not {old}"),
        _ => "has other content".to_owned(),
    };
    let more = match differing.count() {
        0 => String::new(),
        more => format!(", and {more} more"),
    };
    Some(format!("protected path {path} {what}{more}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, mode: &str, text: &str) -> TreeFile {
        TreeFile {
            path: path.into(),
            mode: mode.into(),
            exempt: path.starts_with("notes/"),
            bytes: text.as_bytes().to_vec(),
        }
    }

    #[test]
    fn every_difference_of_a_protected_file_counts() {
        let was = || {
            vec![
                file("src/a", "100644", "1"),
                file("src/b", "100644", "2"),
                file("notes/x", "100644", "old"),
            ]
        };
        assert_eq!(difference(&was(), &was()), None);
        let mut is = was();
        is[2] = file("notes/y", "100755", "new");
        assert_eq!(difference(&was(), &is), None, "exempt paths are free");
        is[1].mode = "100755".into();
        assert_eq!(
            difference(&was(), &is).as_deref(),
            Some("protected path src/b has mode 100755, not 100644")
        );
        is[0].bytes.push(b'\n');
        assert_eq!(
            difference(&was(), &is).as_deref(),
            Some("protected path src/a has other content, and 1 more")
        );
        is.remove(0);
        assert_eq!(
            difference(&was(), &is).as_deref(),
            Some("protected path src/a is missing, and 1 more")
        );
        let mut is = was();
        is.push(file("src/c", "100644", ""));
        assert_eq!(
            difference(&was(), &is).as_deref(),
            Some("protected path src/c is not in it")
        );
    }
}
