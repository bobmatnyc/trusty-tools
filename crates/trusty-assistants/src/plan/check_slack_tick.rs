//! The two look steps of a Slack check's slot (#12800); [`super::check_tick`]
//! runs the claim, the post and the settle for every source, and records the
//! first-listed channels between the two steps.
//! Test: `super::tests::check_slack_tick_tests`.

use chrono::{DateTime, Utc};
use tokio::time::{Instant, timeout_at};

use super::check::CheckNote;
use super::check_slack::{Listed, SLACK_LOOK_LIMIT, SlackSource, list, turn_text};
use super::check_slack_home::scope;
use super::check_tick::CheckPorts;
use super::store::Plan;
use super::tick::slot_local;
use crate::assistants::AssistantHome;

/// A Slack look between its two steps.
pub(super) struct OpenLook {
    source: Box<dyn SlackSource>,
    listed: Listed,
    /// When the whole look ends, [`SLACK_LOOK_LIMIT`] after its start.
    until: Instant,
}

/// The first step: start the server and read the channel list.
///
/// What: the caller has checked that the home may have the check. The start of
/// the server, the list and every read end at [`SLACK_LOOK_LIMIT`] together.
/// Test: `super::tests::check_slack_tick_tests::a_hanging_slack_ends_at_the_look_limit_and_holds_nobody_up`.
pub(super) async fn open(
    home: &AssistantHome,
    ports: &dyn CheckPorts,
    plan: &Plan,
    now: DateTime<Utc>,
) -> Result<OpenLook, String> {
    let until = Instant::now() + SLACK_LOOK_LIMIT;
    let (Some(spec), Some(held)) = (&plan.check, &plan.check_state) else {
        return Err(NO_CHECK.to_string());
    };
    let scope = scope(home)?;
    let looking = async {
        let source = ports.slack(home).await?;
        let listed = list(source.as_ref(), &scope, spec, held, plan.resumed_at, now).await?;
        Ok::<_, String>((source, listed))
    };
    let (source, listed) = timeout_at(until, looking)
        .await
        .map_err(|_| no_answer())??;
    Ok(OpenLook {
        source,
        listed,
        until,
    })
}

impl OpenLook {
    /// What to record before any message is read; see [`Listed::first_listed`].
    pub(super) fn first_listed(&self, plan: &Plan) -> Option<CheckNote> {
        self.listed.first_listed(plan.check_state.as_ref()?)
    }

    /// The second step: the turn text of the new messages and what to record
    /// once it is reported.
    pub(super) async fn read(
        self,
        plan: &Plan,
        slot: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<(String, CheckNote), String> {
        let held = plan.check_state.as_ref().ok_or(NO_CHECK)?;
        let reading = self.listed.read(self.source.as_ref(), held, now);
        let found = timeout_at(self.until, reading)
            .await
            .map_err(|_| no_answer())??;
        let slot = slot_local(plan, slot);
        let text = turn_text(&plan.title, &plan.id, &slot, &plan.instruction, &found);
        Ok((text, found.note))
    }
}

/// The error of a plan that has no check to run.
const NO_CHECK: &str = "the plan has no check";

fn no_answer() -> String {
    let secs = SLACK_LOOK_LIMIT.as_secs();
    format!("Slack gave no answer in {secs} s")
}
