//! The optional check of a plan: look for new items first, and start a turn
//! only when there are some (#12800).
//!
//! Why: a routine such as "every 15 minutes, look at my mail" is an ordinary
//! plan in the one plan store. What it adds is which account to look at, how
//! far the last look got, and how the last look ended.
//! What: [`CheckSpec`] is the setting (source, one account, labels);
//! [`Position`] is how far the mailbox has been reported; [`CheckState`] is
//! what `ta plan list --json` shows. `hide_from_older` writes a check
//! plan's next run into `check_run` and leaves `next_run` null, so a build
//! that does not know checks lists the plan with no next run and never posts
//! its instruction as an ordinary turn with write tools. A Slack check keeps
//! one position per channel ([`super::check_slack_mark::SlackMark`]).
//! Test: `super::tests::check_store_tests`, `super::tests::check_slack_store_tests`.

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use super::PlanError;
use super::check_slack_mark::{SlackMark, checked_exclude};
use super::rule::Rule;
use super::store::{Plan, PlanRecord, RunState};
use super::tick::RETRY_AFTER;

/// How often a check runs when no rule is given.
pub const DEFAULT_CHECK_RULE: Rule = Rule::Every { secs: 15 * 60 };

/// The shortest interval of a check, in seconds.
const MIN_CHECK_SECS: u64 = 5 * 60;

/// The label a check reads when none is given.
pub const DEFAULT_LABEL: &str = "INBOX";

/// Most labels one check may name.
const MAX_LABELS: usize = 10;

/// Longest label or account name, in bytes.
const MAX_NAME_LEN: usize = 100;

/// What a check looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckSource {
    /// New mail in one mailbox.
    Email,
    /// New top-level messages in the joined Slack channels.
    Slack,
    /// A source a later build added. It is never looked at, and it does not
    /// make the rest of the store unreadable.
    #[serde(other)]
    Unknown,
}

/// The check of one plan.
/// Test: `super::tests::check_store_tests::a_check_setting_is_validated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSpec {
    pub source: CheckSource,
    /// The one connector profile this check reads as; [`SLACK_ACCOUNT`] for a
    /// Slack check.
    pub account: String,
    /// The mail labels to look in; a message in any of them counts.
    pub selection: Vec<String>,
    /// The ids of the Slack channels a Slack check does not read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

/// The account of every Slack check: a home has one Slack connection.
pub const SLACK_ACCOUNT: &str = "slack";

impl CheckSpec {
    /// A mail check of `account` in `selection`; an empty selection is
    /// [`DEFAULT_LABEL`].
    pub fn email(account: &str, selection: Vec<String>) -> Result<Self, PlanError> {
        let account = account.trim();
        if account.is_empty() || account.len() > MAX_NAME_LEN {
            return Err(PlanError::Check(format!(
                "`--account` takes one profile name of 1 to {MAX_NAME_LEN} characters"
            )));
        }
        let selection = match selection.is_empty() {
            true => vec![DEFAULT_LABEL.to_string()],
            false => checked_selection(selection)?,
        };
        Ok(Self {
            source: CheckSource::Email,
            account: account.to_string(),
            selection,
            exclude: Vec::new(),
        })
    }

    /// A Slack check of every joined channel but those in `exclude`.
    /// Test: `super::tests::check_slack_store_tests::an_exclusion_takes_channel_ids_only`.
    pub fn slack(exclude: Vec<String>) -> Result<Self, PlanError> {
        Ok(Self {
            source: CheckSource::Slack,
            account: SLACK_ACCOUNT.to_string(),
            selection: Vec::new(),
            exclude: checked_exclude(exclude)?,
        })
    }
}

/// Refuse a rule a check cannot have: one run only, or an interval under
/// [`MIN_CHECK_SECS`].
/// Test: `super::tests::check_store_tests::a_check_needs_a_repeating_rule`,
/// `super::tests::check_store_tests::an_edit_that_does_not_fit_is_refused`.
pub(super) fn check_rule(rule: &Rule) -> Result<(), PlanError> {
    let why = match rule {
        Rule::Once { .. } => "a check needs a repeating rule, not --once",
        Rule::Every { secs } if *secs < MIN_CHECK_SECS => {
            "a check runs every 5 minutes at most; give a longer interval"
        }
        _ => return Ok(()),
    };
    Err(PlanError::Check(why.to_string()))
}

/// `labels` without repeats, or why they cannot be a selection.
///
/// Why: a label goes into the mail search text, so a space, a quote or a
/// brace could widen the search.
/// Test: `super::tests::check_store_tests::a_check_setting_is_validated`.
pub(super) fn checked_selection(labels: Vec<String>) -> Result<Vec<String>, PlanError> {
    let mut out: Vec<String> = Vec::new();
    for label in labels {
        let safe = (1..=MAX_NAME_LEN).contains(&label.len())
            && !label.starts_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'-'));
        if !safe {
            return Err(PlanError::Check(
                "a label takes 1 to 100 of A-Z a-z 0-9 _ . / - and does not start with -"
                    .to_string(),
            ));
        }
        if !out.contains(&label) {
            out.push(label);
        }
    }
    if !(1..=MAX_LABELS).contains(&out.len()) {
        return Err(PlanError::Check(format!(
            "a check takes 1 to {MAX_LABELS} labels"
        )));
    }
    Ok(out)
}

/// How far a mailbox has been reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// Mail received before this instant is not looked at.
    pub after: DateTime<Utc>,
    /// Message ids received since `after` that were already reported.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<String>,
}

/// How a look ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    /// No new item; no turn ran.
    NothingNew,
    /// No new item in what was read, and not everything could be read
    /// ([`CheckState::gap`]); no turn ran.
    Partial,
    /// One turn reported the new items.
    Reported,
    /// The look or its turn failed; the same items come again.
    Failed,
}

/// What a `settled` record says about a finished check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckNote {
    /// Items the turn carried.
    pub items: u32,
    /// Messages passed over because they are not direct mail to the owner.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub left_out: u32,
    /// The position to continue from. Read only on a `done` record.
    pub position: Position,
    /// The channel positions of a Slack check; absent when they are still as
    /// the last record that holds them says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack: Option<SlackMark>,
    /// What the look could not read: counts and fixed words, no message text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<String>,
}

impl CheckNote {
    /// Whether this note, in a `fired` record, holds the channels a Slack look
    /// has just listed and not what is about to be posted (#12800).
    ///
    /// Why: no new field or record kind, so every build that knows checks
    /// still reads the store. A batch that is posted has at least one item.
    /// Test: `super::tests::check_slack_store_tests::a_stored_batch_keeps_the_start_of_a_channel_listed_after_it`.
    pub(super) fn is_listing(&self) -> bool {
        self.items == 0 && self.slack.is_some()
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A change made in place by `ta plan edit`; `None` keeps the old value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanEdit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<Rule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Vec<String>>,
    /// The whole new exclusion list of a Slack check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
}

/// Where a check stands, folded from its records.
/// Test: `super::tests::check_store_tests::the_position_moves_only_when_a_slot_is_done`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckState {
    /// When the last check that has ended began, whatever its result.
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_result: Option<CheckResult>,
    /// Items the last reported turn carried.
    pub new_items: u32,
    /// List and promotional messages the last successful check left out.
    pub left_out: u32,
    /// The thread of the last reported turn.
    pub last_thread: Option<String>,
    /// The last failure; kept after a later success, with its time.
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
    /// The channels of a Slack check and how far each was reported; `None`
    /// before the first successful look and for every other source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slack: Option<SlackMark>,
    /// What the last successful look could not read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gap: Option<String>,
    /// Channels excluded while a slot runs: that slot looked before, so its
    /// record must not bring their positions back.
    #[serde(skip)]
    dropped: Vec<String>,
    /// How far the mailbox has been reported.
    #[serde(skip)]
    pub position: Position,
    /// The items posted for the slot in flight, to adopt once it is done.
    #[serde(skip)]
    pub batch: Option<CheckNote>,
}

impl CheckState {
    /// The state of a plan created at `at`: mail from before it is not new.
    pub(super) fn new(at: DateTime<Utc>) -> Self {
        Self {
            last_checked_at: None,
            last_result: None,
            new_items: 0,
            left_out: 0,
            last_thread: None,
            last_error: None,
            last_error_at: None,
            slack: None,
            gap: None,
            dropped: Vec::new(),
            position: Position {
                after: at,
                seen: Vec::new(),
            },
            batch: None,
        }
    }

    /// Take a `fired` record of `at`; `again` when it re-claims the slot in
    /// flight, which keeps its batch.
    ///
    /// What: a record with a `batch` is written at the time of its look, so the
    /// channels that look listed first start there now. Its `settled` record
    /// can come much later, from another runner, and a second look of the slot
    /// can come before it (#12800). A listing ([`CheckNote::is_listing`]) gives
    /// those starts before any message is read. It keeps the batch in flight,
    /// and adds them to it, because that batch's map may still be adopted.
    /// A record without a batch is a new claim: a runner that looked before an
    /// exclusion has lost the slot, so nothing is left to drop.
    /// Test: `super::tests::check_slack_tick_tests::a_runner_that_died_in_the_turn_loses_no_message_of_a_new_channel`,
    /// `super::tests::check_slack_tick_tests::a_look_that_fails_after_the_list_loses_no_message_of_a_new_channel`,
    /// `super::tests::check_slack_store_tests::a_stored_batch_keeps_the_start_of_a_channel_listed_after_it`.
    pub(super) fn claim(&mut self, at: DateTime<Utc>, again: bool, batch: Option<&CheckNote>) {
        if batch.is_none() {
            self.dropped.clear();
        }
        let mut held = self.batch.take().filter(|_| again);
        if let Some(looked) = batch.and_then(|note| note.slack.as_ref()) {
            let stored = held.as_mut().and_then(|note| note.slack.as_mut());
            for map in [self.slack.as_mut(), stored].into_iter().flatten() {
                map.add_first_listed(looked.clone(), at);
            }
        }
        self.batch = batch.filter(|note| !note.is_listing()).cloned().or(held);
    }

    /// Take a `settled` record: the position moves only on `done`.
    pub(super) fn settle(
        &mut self,
        at: DateTime<Utc>,
        state: RunState,
        error: Option<&str>,
        thread: Option<&str>,
        note: Option<&CheckNote>,
    ) {
        self.batch = None;
        self.last_checked_at = Some(at);
        match (state, note) {
            (RunState::Done, Some(note)) => {
                self.position = note.position.clone();
                self.left_out = note.left_out;
                if note.slack.is_some() {
                    self.slack = note.slack.clone();
                }
                self.gap = note.gap.clone();
                self.last_result = Some(match (note.items, &note.gap) {
                    (0, None) => CheckResult::NothingNew,
                    (0, Some(_)) => CheckResult::Partial,
                    _ => CheckResult::Reported,
                });
                if note.items > 0 {
                    self.new_items = note.items;
                    self.last_thread = thread.map(str::to_string);
                }
            }
            // `done` with no note names no position, so it is not trusted.
            _ => {
                self.last_result = Some(CheckResult::Failed);
                self.last_error = Some(error.unwrap_or("ended without a position").to_string());
                self.last_error_at = Some(at);
            }
        }
        for id in std::mem::take(&mut self.dropped) {
            self.forget_channel(&id);
        }
    }

    /// Drop the position of channel `id`, also from the batch in flight, so
    /// that it starts anew when it is read again.
    fn forget_channel(&mut self, id: &str) {
        let stored = self.batch.as_mut().and_then(|note| note.slack.as_mut());
        for map in [self.slack.as_mut(), stored].into_iter().flatten() {
            map.channels.remove(id);
        }
    }
}

impl Plan {
    /// When the runner next has work for this plan.
    ///
    /// Why: a check whose last slot is still running takes no new slot
    /// (`super::check_tick`), so its past next run must not wake the runner
    /// every second.
    /// What: the next run; for such a check, not before the slot in flight may
    /// be taken up again.
    /// Test: `super::tests::check_tick_tests::a_running_slot_holds_the_next_one_back`.
    pub(super) fn wake_at(&self) -> Option<DateTime<Utc>> {
        let next = self.next_run?;
        let running = self.check.is_some() && self.last_state == Some(RunState::Running);
        match self.fired_at.filter(|_| running) {
            // One second later: the retry needs more than `RETRY_AFTER`.
            Some(at) => Some(next.max(at + RETRY_AFTER + TimeDelta::seconds(1))),
            None => Some(next),
        }
    }

    /// Take an edit's new values; whether there was one (#12800).
    ///
    /// What: a newly excluded channel loses its position, so a later
    /// re-include starts at that moment, also when no look ran in between.
    /// Test: `super::tests::check_slack_store_tests::an_exclusion_forgets_the_channel_position`.
    pub(super) fn apply_edit(&mut self, edit: Option<&PlanEdit>) -> bool {
        let Some(edit) = edit else {
            return false;
        };
        if let Some(rule) = &edit.rule {
            self.rule = rule.clone();
        }
        if let (Some(labels), Some(check)) = (&edit.selection, &mut self.check) {
            check.selection = labels.clone();
        }
        if let (Some(exclude), Some(check), Some(state)) =
            (&edit.exclude, &mut self.check, &mut self.check_state)
        {
            for id in exclude.iter().filter(|id| !check.exclude.contains(id)) {
                state.forget_channel(id);
                if self.last_state == Some(RunState::Running) {
                    state.dropped.push(id.clone());
                }
            }
            check.exclude = exclude.clone();
        }
        true
    }
}

/// `record` as it is written: for a check plan the next run moves from
/// `next_run`, which every build reads, to `check_run`, which only a build
/// that knows checks reads.
/// Test: `super::tests::check_store_tests::an_older_build_reads_the_store_and_never_fires_the_check`.
pub(super) fn hide_from_older(mut record: PlanRecord, is_check: bool) -> PlanRecord {
    match &mut record {
        PlanRecord::Created {
            next_run,
            check_run,
            ..
        }
        | PlanRecord::Resumed {
            next_run,
            check_run,
            ..
        }
        | PlanRecord::Fired {
            next_run,
            check_run,
            ..
        }
        | PlanRecord::Skipped {
            next_run,
            check_run,
            ..
        } if is_check => *check_run = next_run.take(),
        _ => {}
    }
    record
}
