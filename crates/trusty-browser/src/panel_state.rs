//! #13300: the Architect side panel's persisted broker state (`<state>/panel-state.json`).
//!
//! Why: a panel thread keeps one task id across broker restarts, the operator
//! socket attests only rows this broker wrote, and a reply is pushed once even
//! when the broker restarts between reading and delivering it.
//! What: [`PanelState`] holds the thread table, the row records (row id plus the
//! sha256 of the row's line), the reply-file offset, undelivered replies, the
//! delivered markers and two ignore counters. [`load`] refuses a state file that
//! is not owner-only; [`save`] writes a 0600 temp file and renames it over.
//! [`PanelState::task_for`] mints `pn-T<xx>@MMDD` ids first-free.
//! Test: `task_ids_are_first_free_and_skip_00_l_and_o`,
//! `a_thread_keeps_its_task_id`, `state_round_trips_and_a_shared_file_is_refused`
//! in `panel_tests.rs`.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::panel::PanelError;

/// The task id digits: base 36 without `l` and `o` (`task_tag.py` `IL_ID`).
pub const ALPHABET: &[u8; 34] = b"0123456789abcdefghijkmnpqrstuvwxyz";
/// State file name inside the broker state directory.
pub const STATE_FILE: &str = "panel-state.json";
/// Row records kept for attestation; the oldest are dropped first.
pub const MAX_ROWS: usize = 2_000;
/// Delivered reply markers kept; the oldest are dropped first.
pub const MAX_DELIVERED: usize = 4_096;
/// Threads kept; past it the least recently used thread is dropped.
pub const MAX_THREADS: usize = 4_096;

/// One panel thread, owned by the profile that opened it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    /// The panel's thread name.
    pub thread: String,
    /// Profile that opened the thread; replies go only to its port.
    pub profile: String,
    /// `pn-T<xx>@MMDD`, minted once.
    pub task_id: String,
    /// Last-use sequence number, for least-recently-used eviction.
    pub seq: u64,
}

/// A row this broker appended to `pm-messages.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowRecord {
    /// The row's `row_id` field.
    pub row_id: String,
    /// Lowercase hex sha256 of the row's line, without its newline.
    pub sha256: String,
    /// The row's `owner` flag as decided at write time.
    pub owner: bool,
    /// The row's thread.
    pub thread: String,
    /// The row's task id.
    pub task_id: String,
}

/// A reply read from `panel-replies.jsonl` and not yet pushed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    /// Panel thread the task id belongs to.
    pub thread: String,
    /// Profile whose port receives it.
    pub profile: String,
    /// The thread's task id.
    pub task_id: String,
    /// The Architect's reply id.
    pub reply_id: String,
    /// Reply text.
    pub text: String,
}

/// Everything the panel persists.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelState {
    /// Threads, keyed by `(profile, thread)`.
    #[serde(default)]
    pub threads: Vec<Thread>,
    /// Last thread sequence number handed out.
    #[serde(default)]
    pub next_seq: u64,
    /// #13300: every task id ever issued; a slot in it is never minted again.
    ///
    /// Why: an evicted thread's id, or the same `@MMDD` a year on, must not reach
    /// a new thread, or a late reply to it would go to the wrong port. Bound: at
    /// most 1155 ids per `MMDD`, so at most 366 x 1155 ids (about 423k, under
    /// 6 MB) for the broker's whole life; in practice the panel's thread count.
    #[serde(default)]
    pub issued: BTreeSet<String>,
    /// Row records, oldest first.
    #[serde(default)]
    pub rows: Vec<RowRecord>,
    /// The reply file the offset belongs to.
    #[serde(default)]
    pub replies_source: Option<String>,
    /// Bytes of complete lines consumed from the reply file.
    #[serde(default)]
    pub replies_offset: u64,
    /// `(st_dev, st_ino)` of the reply file the offset belongs to.
    #[serde(default)]
    pub replies_file: Option<(u64, u64)>,
    /// Replies read but not yet acknowledged by the extension.
    #[serde(default)]
    pub pending: Vec<Reply>,
    /// Reply ids the extension acknowledged, oldest first.
    #[serde(default)]
    pub delivered: Vec<String>,
    /// Replies naming a task id no thread has.
    #[serde(default)]
    pub unknown_replies: u64,
    /// Reply lines that are not a well-formed reply.
    #[serde(default)]
    pub malformed_replies: u64,
}

/// The two-digit slot `i` (`0..34*34`) in [`ALPHABET`].
pub fn slot(i: usize) -> String {
    let hi = ALPHABET[(i / ALPHABET.len()) % ALPHABET.len()];
    let lo = ALPHABET[i % ALPHABET.len()];
    String::from_utf8_lossy(&[hi, lo]).into_owned()
}

/// The first free slot, skipping `00`; `None` when all 1155 are taken.
pub fn first_free(used: &HashSet<String>) -> Option<String> {
    (1..ALPHABET.len() * ALPHABET.len())
        .map(slot)
        .find(|s| !used.contains(s))
}

impl PanelState {
    /// The task id of `profile`'s thread, minting `pn-T<first free>@<mmdd>` on first use.
    ///
    /// Why: one task id per `(profile, thread)`, stable across restarts; keying by
    /// profile stops a second paired profile from taking another's thread and its
    /// replies (#13300). Slots are unique per `@MMDD` day rather than for ever, so
    /// the 1155 slots bound one day's new threads, not the panel's lifetime; a
    /// thread keeps its id on later days, and old threads leave by LRU at
    /// [`MAX_THREADS`]. Every id is unique: the day is part of it, and a slot is
    /// free only if no task id with that slot and `MMDD` was ever issued
    /// ([`PanelState::issued`]), so an id is never re-issued after eviction, a
    /// date wrap or a restart; a day with no never-issued slot fails closed.
    /// What: an existing thread keeps its id; a new one takes the lowest slot
    /// that no kept thread holds for `mmdd`, never `00`, digits from [`ALPHABET`].
    /// Test: `task_ids_are_first_free_and_skip_00_l_and_o`, `a_thread_keeps_its_task_id`,
    /// `a_new_day_mints_after_a_day_is_exhausted`,
    /// `a_thread_name_collision_keeps_replies_with_the_first_profile`,
    /// `an_issued_task_id_is_never_minted_again`.
    pub fn task_for(
        &mut self,
        thread: &str,
        profile: &str,
        mmdd: &str,
    ) -> Result<String, PanelError> {
        self.next_seq += 1;
        let seq = self.next_seq;
        if let Some(t) = self
            .threads
            .iter_mut()
            .find(|t| t.profile == profile && t.thread == thread)
        {
            t.seq = seq;
            return Ok(t.task_id.clone());
        }
        let day = format!("@{mmdd}");
        let used: HashSet<String> = self
            .threads
            .iter()
            .map(|t| &t.task_id)
            .chain(self.issued.iter())
            .filter(|id| id.ends_with(&day))
            .filter_map(|id| id.get(4..6).map(str::to_owned))
            .collect();
        let free = first_free(&used).ok_or(PanelError::TaskIdsExhausted)?;
        let task_id = format!("pn-T{free}{day}");
        self.issued.insert(task_id.clone());
        self.threads.push(Thread {
            thread: thread.to_owned(),
            profile: profile.to_owned(),
            task_id: task_id.clone(),
            seq,
        });
        if self.threads.len() > MAX_THREADS
            && let Some(oldest) = (0..self.threads.len()).min_by_key(|&i| self.threads[i].seq)
        {
            self.threads.remove(oldest);
        }
        Ok(task_id)
    }

    /// The thread whose task id is `task_id`.
    pub fn thread_of(&self, task_id: &str) -> Option<&Thread> {
        self.threads.iter().find(|t| t.task_id == task_id)
    }

    /// Record a written row, dropping the oldest past [`MAX_ROWS`].
    pub fn record_row(&mut self, record: RowRecord) {
        self.rows.push(record);
        let excess = self.rows.len().saturating_sub(MAX_ROWS);
        self.rows.drain(..excess);
    }

    /// The record of the row this broker wrote with this id and line digest.
    pub fn attests(&self, row_id: &str, sha256: &str) -> Option<&RowRecord> {
        self.rows
            .iter()
            .find(|r| r.row_id == row_id && r.sha256 == sha256)
    }

    /// True when `reply_id` is pending or already delivered.
    pub fn knows_reply(&self, reply_id: &str) -> bool {
        self.delivered.iter().any(|d| d == reply_id)
            || self.pending.iter().any(|p| p.reply_id == reply_id)
    }

    /// Acknowledge `profile`'s pending reply: `true` when it is now (or already) delivered.
    pub fn ack(&mut self, profile: &str, reply_id: &str) -> bool {
        if self
            .pending
            .iter()
            .any(|p| p.reply_id == reply_id && p.profile == profile)
        {
            self.mark_delivered(reply_id);
            return true;
        }
        self.delivered.iter().any(|d| d == reply_id)
    }

    /// Move a pending reply to the delivered markers.
    pub fn mark_delivered(&mut self, reply_id: &str) {
        self.pending.retain(|p| p.reply_id != reply_id);
        self.delivered.push(reply_id.to_owned());
        let excess = self.delivered.len().saturating_sub(MAX_DELIVERED);
        self.delivered.drain(..excess);
    }
}

/// Read the state; a missing file is the empty state.
///
/// Why: a corrupt or foreign-owned state must not silently reset the delivered
/// markers (a reply would be pushed twice) or the row records.
/// What: `lstat` first; anything but an owner-only regular file, or JSON that does
/// not match [`PanelState`], is [`PanelError::StateUnavailable`].
/// Test: `state_round_trips_and_a_shared_file_is_refused`.
pub fn load(state_dir: &Path) -> Result<PanelState, PanelError> {
    let path = state_dir.join(STATE_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if crate::private::private_file(&meta) => {}
        Ok(_) => return Err(PanelError::StateUnavailable),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(PanelState::default()),
        Err(_) => return Err(PanelError::StateUnavailable),
    }
    let bytes = fs::read(&path).map_err(|_| PanelError::StateUnavailable)?;
    serde_json::from_slice(&bytes).map_err(|_| PanelError::StateUnavailable)
}

/// Write the state atomically (0600 temp file in the same directory, then rename).
pub fn save(state_dir: &Path, state: &PanelState) -> Result<(), PanelError> {
    let body = serde_json::to_vec(state).map_err(|e| PanelError::Persist(io::Error::other(e)))?;
    let mut tmp = tempfile::NamedTempFile::new_in(state_dir).map_err(PanelError::Persist)?;
    tmp.write_all(&body).map_err(PanelError::Persist)?;
    tmp.as_file().sync_all().map_err(PanelError::Persist)?;
    tmp.persist(state_dir.join(STATE_FILE))
        .map_err(|e| PanelError::Persist(e.error))?;
    Ok(())
}

/// Days since 1970-01-01 to a proleptic Gregorian `(year, month, day)`.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    // Both are bounded (1..=12, 1..=31) by construction.
    (year, month as u32, day as u32)
}

/// `MMDD` (UTC) of a Unix time.
pub fn mmdd(secs: f64) -> String {
    let (_, m, d) = civil((secs as i64).div_euclid(86_400));
    format!("{m:02}{d:02}")
}

/// `%Y-%m-%dT%H:%M:%SZ` (UTC) of a Unix time, as `pm_intake.iso`.
pub fn iso(secs: f64) -> String {
    let whole = secs as i64;
    let (y, m, d) = civil(whole.div_euclid(86_400));
    let rem = whole.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}
