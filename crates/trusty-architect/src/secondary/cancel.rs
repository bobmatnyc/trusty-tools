//! The `cancel` command: drops the request that waits (#13886).
//!
//! Why: `begin` refuses while `pending.json` is there, so a request whose
//! prompt never came, or a record nothing can use, blocked intake until
//! someone removed the file by hand.
//! What: [`run`] removes `pending.json` under the lock `begin` takes, whatever
//! it holds. It never reads or writes `current.json`: a turn that is running
//! keeps its limits. The Python script had no such command.
//! Test: `tests/secondary_match_cancel.rs`.

use std::io::ErrorKind;
use std::path::Path;

use super::fsio::{os, unlink, with_dir_lock};
use super::pyerr::PyErr;
use super::sender::{STAGED, record_in, request_of};
use crate::argparse::HELP;
use crate::argparse_sub::Sub;
use crate::pystr::py_repr;
use crate::writers::{Outcome, outcome};

/// The exit code when no request is staged.
const NOTHING_STAGED: i32 = 3;

/// The command line of `cancel`.
pub(super) const SUB: Sub = Sub {
    name: "cancel",
    opts: &[HELP],
    pos: &[],
    usage: "usage: secondary-guard.py cancel [-h]\n",
    help: "usage: secondary-guard.py cancel [-h]

Remove the staged request, or a pending.json nothing can use.
Exit 0: removed; 1: could not remove it; 3: no request is staged.

options:
  -h, --help  show this help message and exit
",
};

/// Why: see the module doc.
/// What: exit 0 and one stdout line that names what was removed;
/// [`NOTHING_STAGED`] when nothing is staged; 1 with the error when the
/// removal fails. The line that `begin` printed still gets no tools when it
/// arrives late, because it carries the marker. The guard keeps no memory of
/// the cancelled text, so the same text WITHOUT the marker counts as the
/// owner's after a cancel, until every sender submits `begin`'s line
/// (criterion 7 of #13886).
/// Test: `cancel_says_what_it_cancelled_and_exits_3_for_nothing`,
/// `a_failed_cancel_is_an_error_and_removes_nothing`,
/// `the_late_line_of_a_cancelled_request_gets_no_tools`.
pub(super) fn run(d: &Path) -> Outcome {
    match remove(d) {
        Ok(Some(what)) => outcome(
            format!("secondary-guard: cancelled {what}\n"),
            String::new(),
            0,
        ),
        Ok(None) => outcome(
            String::new(),
            "secondary-guard: nothing to cancel: no request is staged\n".to_owned(),
            NOTHING_STAGED,
        ),
        Err(e) => outcome(
            String::new(),
            format!("secondary-guard: cannot cancel: {}\n", e.text),
            1,
        ),
    }
}

/// Removes `pending.json` and says what it was; `None` when there is none. A
/// directory in its place goes only when it is empty.
///
/// # Errors
/// The `OSError` of the lock, the lookup or the removal.
fn remove(d: &Path) -> Result<Option<String>, PyErr> {
    let pending = d.join(STAGED);
    with_dir_lock(d, || {
        let meta = match std::fs::symlink_metadata(&pending) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => other.map_err(os(&pending))?,
        };
        if meta.is_dir() {
            // `remove_dir` refuses a directory that holds anything.
            std::fs::remove_dir(&pending).map_err(os(&pending))?;
            return Ok(Some("an empty directory named pending.json".to_owned()));
        }
        let doc = record_in(&pending);
        let what = doc.as_ref().and_then(request_of).map_or_else(
            || "an unusable pending.json".to_owned(),
            |(m, _)| format!("request {} of {} via {}", py_repr(m.id), m.user, m.channel),
        );
        unlink(&pending, false)?;
        Ok(Some(what))
    })
}
