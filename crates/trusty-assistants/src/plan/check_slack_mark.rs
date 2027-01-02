//! What a Slack check records: how far each channel was reported, and which
//! channels it leaves out (#12800).
//!
//! Why: a mailbox has one position, Slack has one per channel. The record is
//! kept in `plans.jsonl`, so it holds ids, names, times and states only, never
//! message text.
//! What: [`SlackMark`] is the channel map of a `settled` record; [`slack_ts`]
//! and [`ts_key`] turn an instant into Slack's `seconds.micros` form and order
//! two of them; [`checked_exclude`] validates `--exclude`.
//! Test: `super::tests::check_slack_store_tests`.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::PlanError;
use crate::ask::slack_channels::is_channel_id;

/// Most channels one check may leave out.
const MAX_EXCLUDED: usize = 200;

/// What the last complete channel list said of a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelState {
    /// The connection is a member, so the channel is read.
    Joined,
    /// Slack did not say whether the connection is a member; not read.
    Unknown,
    /// Left out by the owner; not read.
    Excluded,
    /// A state a later build added.
    #[serde(other)]
    Other,
}

/// One channel of a check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMark {
    pub name: String,
    pub state: ChannelState,
    /// The time of the newest message handled; an excluded channel has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
}

/// The channels of a check, by id, and where the next look begins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackMark {
    pub channels: BTreeMap<String, ChannelMark>,
    /// The channel to read first, when the last look did not get to all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

impl SlackMark {
    /// Whether this map says where channel `id` starts.
    pub(super) fn has_start(&self, id: &str) -> bool {
        self.channels.get(id).is_some_and(|mark| mark.ts.is_some())
    }

    /// Take from `looked`, the map of a look at `at` that has not reported
    /// yet, the channels this map has no start of.
    ///
    /// Why: a channel is read from the moment it is first listed. Without this
    /// a turn that fails, or that no runner sees end, would move that moment
    /// to the next look, and what was written in between would be lost.
    /// What: the start is the look's own time at the latest, so a message that
    /// look carried and did not deliver still comes. An entry without a time (a
    /// channel that was excluded) takes it too; one with a time is not touched.
    /// Test: `super::tests::check_slack_store_tests::a_failed_turn_keeps_the_start_of_a_new_channel`,
    /// `super::tests::check_slack_tick_tests::a_channel_taken_back_keeps_its_start_when_the_turn_fails`,
    /// `super::tests::check_slack_tick_tests::a_runner_that_died_in_the_turn_loses_no_message_of_a_new_channel`.
    pub(super) fn add_first_listed(&mut self, looked: SlackMark, at: DateTime<Utc>) {
        let latest = slack_ts(at);
        for (id, mut mark) in looked.channels {
            if mark.ts.as_deref().and_then(ts_key) > ts_key(&latest) {
                mark.ts = Some(latest.clone());
            }
            if !self.has_start(&id) {
                self.channels.insert(id, mark);
            }
        }
    }
}

/// `at` as a Slack message time.
/// Test: `super::tests::check_slack_store_tests::slack_times_order_by_value`.
pub(super) fn slack_ts(at: DateTime<Utc>) -> String {
    format!("{}.{:06}", at.timestamp(), at.timestamp_subsec_micros())
}

/// The order of a Slack message time: seconds, then microseconds; `None` for
/// any other text.
/// Test: `super::tests::check_slack_store_tests::slack_times_order_by_value`.
pub(super) fn ts_key(ts: &str) -> Option<(u64, u32)> {
    let (secs, micros) = ts.split_once('.')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(secs) || !digits(micros) || micros.len() > 6 {
        return None;
    }
    Some((secs.parse().ok()?, format!("{micros:0<6}").parse().ok()?))
}

/// `ids` without repeats, or why they cannot be left out.
///
/// What: channel ids only, so a direct message id is refused too; an empty
/// list leaves nothing out.
/// Test: `super::tests::check_slack_store_tests::an_exclusion_takes_channel_ids_only`.
pub(super) fn checked_exclude(ids: Vec<String>) -> Result<Vec<String>, PlanError> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        if !is_channel_id(&id) {
            return Err(PlanError::Check(
                "`--exclude` takes channel ids: C or G, then upper-case letters and digits"
                    .to_string(),
            ));
        }
        if !out.contains(&id) {
            out.push(id);
        }
    }
    if out.len() > MAX_EXCLUDED {
        return Err(PlanError::Check(format!(
            "a check leaves out at most {MAX_EXCLUDED} channels"
        )));
    }
    Ok(out)
}
