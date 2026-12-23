//! The cadence clocks of the script steps, in memory or in one file (#12301).
//!
//! Why: after the cutover the scheduler starts `poll --once` as a new process
//! every 60 s. Clocks kept in memory only made every script due in every
//! process, so the 300 s scripts ran each minute.
//! What: [`ScriptClocks`] holds each step's last start and the ledger shim's
//! last failures. By default they live in memory, as the loops keep them.
//! [`ScriptClocks::open`] ties them to a file: a start is then saved before
//! the script runs, and a start that cannot be saved does not happen and
//! leaves a [`ScriptClocks::fault`]. A script whose spawn then failed is due
//! again in the next process ([`ScriptClocks::release`]); its failed starts in
//! a row are counted, and [`START_ALERT_AFTER`] of them are the cycle's
//! `script_clocks:start:<script>` alert (#13834). It also keeps how the
//! started runs ended ([`RunLog`], #13847). A missing or broken
//! file reads as "never ran"; a start later than now is dropped (the clock
//! moved back). Only `Runner::run_single` opens the file, live and under
//! `poll.lock`.
//! Test: `tests/script_clocks_12301.rs`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::script_exits::RunLog;
use crate::classify::Alert;
use crate::ledger::store::write_atomic;

/// Seconds a step on the file's clocks may start early. Two processes the
/// scheduler starts 60 s apart read the time 59.x s or 60.x s apart; without
/// this a 60 s step would miss every cycle that starts a little early.
const CLOCK_SLACK: f64 = 10.0;

/// #13834: failed starts in a row that raise a timed script's alert.
const START_ALERT_AFTER: u32 = 3;

/// What the clock file holds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Book {
    /// Step name to its last start, in Unix seconds.
    last: BTreeMap<String, f64>,
    /// The ledger shim's last failures, carried over the cycles it skips.
    #[serde(default)]
    shim_failing: Vec<Alert>,
    /// #13834: script name to its failed starts in a row. `last` cannot tell
    /// them: a script that never started has none, and an old one may only
    /// mean that no poll ran. A file without this field has none.
    #[serde(default)]
    failed_starts: BTreeMap<String, u32>,
    /// #13847: how the started runs ended. A file without this field has none.
    #[serde(default)]
    runs: RunLog,
}

/// The clocks; see the module docs.
#[derive(Debug, Default)]
pub(super) struct ScriptClocks {
    book: Book,
    file: Option<PathBuf>,
    fault: Option<String>,
}

impl ScriptClocks {
    /// The clocks in `file` at `now`, and one log line when it is broken.
    pub(super) fn open(file: PathBuf, now: f64) -> (Self, Option<String>) {
        let (mut book, line) = match read(&file) {
            Ok(book) => (book, None),
            Err(why) => {
                let line = format!(
                    "script clocks ERROR {}: {why}; every timed script is due once",
                    file.display()
                );
                (Book::default(), Some(line))
            }
        };
        // #12301: a start in the future would block its script until then.
        book.last.retain(|_, at| *at <= now);
        let clocks = Self {
            book,
            file: Some(file),
            fault: None,
        };
        (clocks, line)
    }

    /// True when `name` never started or last started `every` seconds before
    /// `now`, less [`CLOCK_SLACK`] on a file's clocks.
    pub(super) fn is_due(&self, name: &str, every: f64, now: f64) -> bool {
        let slack = if self.file.is_some() {
            CLOCK_SLACK
        } else {
            0.0
        };
        self.book
            .last
            .get(name)
            .is_none_or(|at| now - at >= every - slack)
    }

    /// Records `now` as the start of each of `names`. False when that could
    /// not be saved: the caller must then start none of them.
    pub(super) fn claim(&mut self, names: &[&str], now: f64) -> bool {
        let mut next = self.book.clone();
        for name in names {
            next.last.insert((*name).to_owned(), now);
        }
        self.store(next, "the timed steps did not start")
    }

    /// Counts one more failed start of each of `failed` (#13834), and takes
    /// back their claims and those of `with` (flags of the same scripts, not
    /// counted) so the next process starts them again; the other claims stay.
    /// Clocks in memory keep the claims, as the prototype's loop does. A save
    /// that fails changes nothing and leaves a [`Self::fault`].
    /// Test: `a_failed_start_is_due_again_in_the_next_process`,
    /// `an_unsaved_release_raises_the_write_alert`,
    /// `a_third_failed_start_alerts_until_the_script_starts`.
    pub(super) fn release(&mut self, failed: &[&str], with: &[&str]) {
        if failed.is_empty() {
            return;
        }
        let names = [failed, with].concat();
        let mut next = self.book.clone();
        if self.file.is_some() {
            for name in &names {
                next.last.remove(*name);
            }
        }
        for name in failed {
            let count = next.failed_starts.entry((*name).to_owned()).or_default();
            *count = count.saturating_add(1);
        }
        let effect = format!(
            "the failed start of {} is not tried again before its next period and not counted",
            names.join(", ")
        );
        self.store(next, &effect);
    }

    /// Drops the failed-start count of each script `failing` is false for
    /// (#13834); a file is written only on a change. A save that fails keeps
    /// the counts and leaves a [`Self::fault`].
    /// Test: `a_script_switched_off_clears_its_start_alert`,
    /// `an_unsaved_count_is_not_taken_as_saved`.
    pub(super) fn keep_failing(&mut self, failing: impl Fn(&str) -> bool) {
        if self.book.failed_starts.keys().all(|name| failing(name)) {
            return;
        }
        let mut next = self.book.clone();
        next.failed_starts.retain(|name, _| failing(name));
        self.store(next, "an ended start failure stays on record");
    }

    /// The scripts whose last [`START_ALERT_AFTER`] starts or more failed.
    pub(super) fn not_starting(&self) -> Vec<String> {
        let counts = self.book.failed_starts.iter();
        counts
            .filter(|(_, n)| **n >= START_ALERT_AFTER)
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// How the timed scripts' runs ended (#13847).
    pub(super) fn runs(&self) -> &RunLog {
        &self.book.runs
    }

    /// Applies `change` to the run counts (#13847); a file is written only on
    /// a change. A save that fails keeps the old counts, so the same results
    /// are counted by the next cycle, and leaves a [`Self::fault`].
    /// Test: `an_unsaved_exit_count_is_not_taken_as_saved`.
    pub(super) fn update_runs(&mut self, change: impl FnOnce(&mut RunLog)) {
        let mut next = self.book.clone();
        change(&mut next.runs);
        if next.runs != self.book.runs {
            self.store(next, "the timed scripts' results are not counted");
        }
    }

    /// The ledger shim's failures from its last run.
    pub(super) fn shim_failing(&self) -> Vec<Alert> {
        self.book.shim_failing.clone()
    }

    /// Records the ledger shim's failures; a file is written only on a change.
    /// False when they could not be saved: the old ones then stay (#13834).
    #[must_use]
    pub(super) fn set_shim_failing(&mut self, failing: &[Alert]) -> bool {
        if self.book.shim_failing == failing {
            return true;
        }
        let mut next = self.book.clone();
        next.shim_failing = failing.to_vec();
        self.store(next, "the ledger step's failures were not kept")
    }

    /// The first save that failed and its effect, when one did.
    pub(super) fn fault(&self) -> Option<&str> {
        self.fault.as_deref()
    }

    /// Saves `next` (when there is a file), then keeps it. A failed save is
    /// the fault, with its `effect`.
    fn store(&mut self, next: Book, effect: &str) -> bool {
        if let Some(file) = &self.file
            && let Err(why) = save(file, &next)
        {
            // #12301: the first one stays; the ledger step's failed claim,
            // later in the cycle, must not hide an unsaved release.
            if self.fault.is_none() {
                self.fault = Some(format!("clocks not saved, so {effect}: {why}"));
            }
            return false;
        }
        self.book = next;
        true
    }
}

/// The book in `file`; a missing file is an empty one.
fn read(file: &Path) -> Result<Book, String> {
    match fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Book::default()),
        Err(e) => Err(e.to_string()),
    }
}

/// Writes `book` over `file` atomically.
fn save(file: &Path, book: &Book) -> Result<(), String> {
    let text = serde_json::to_string(book).map_err(|e| e.to_string())?;
    write_atomic(file, text + "\n").map_err(|e| e.to_string())
}
