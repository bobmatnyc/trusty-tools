//! The look step of a Slack check's slot (#12800); [`super::check_tick`] runs
//! the claim, the post and the settle for every source.
//! Test: `super::tests::check_slack_tick_tests`.

use chrono::{DateTime, Utc};
use tokio::time::timeout;

use super::check::CheckNote;
use super::check_slack::{SLACK_LOOK_LIMIT, look, turn_text};
use super::check_slack_home::scope;
use super::check_tick::CheckPorts;
use super::store::Plan;
use super::tick::slot_local;
use crate::assistants::AssistantHome;

/// The turn text of the new messages and what to record once it is reported.
///
/// What: the caller has checked that the home may have the check. The start of
/// the server, the list and every read end at [`SLACK_LOOK_LIMIT`] together.
/// Test: `super::tests::check_slack_tick_tests::a_hanging_slack_ends_at_the_look_limit_and_holds_nobody_up`.
pub(super) async fn look_at(
    home: &AssistantHome,
    ports: &dyn CheckPorts,
    plan: &Plan,
    slot: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<(String, CheckNote), String> {
    let (Some(spec), Some(held)) = (&plan.check, &plan.check_state) else {
        return Err("the plan has no check".to_string());
    };
    let scope = scope(home)?;
    let looking = async {
        let source = ports.slack(home).await?;
        look(source.as_ref(), &scope, spec, held, plan.resumed_at, now).await
    };
    let found = timeout(SLACK_LOOK_LIMIT, looking).await.map_err(|_| {
        let secs = SLACK_LOOK_LIMIT.as_secs();
        format!("Slack gave no answer in {secs} s")
    })??;
    let slot = slot_local(plan, slot);
    let text = turn_text(&plan.title, &plan.id, &slot, &plan.instruction, &found);
    Ok((text, found.note))
}
