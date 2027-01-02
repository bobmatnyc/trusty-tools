//! The real [`CheckPorts`]: what a plan with a check reads and posts through
//! (#12800).
//!
//! Why: the poster of scheduled turns ([`super::tick::DaemonPoster`]) must
//! hold no way to a mailbox or to Slack. The connections a look opens are here,
//! in a value of their own, and `super::cli_run` passes it to the runner beside
//! the poster.
//! What: [`LiveChecks`] reads mail through [`LiveMail`], opens the read-only
//! Slack connection of one look, and posts the check turn.
//! Test: `crate::handoff::tests::notify_tests::the_tick_path_holds_no_send_route_and_no_credential`
//! for the poster's side,
//! `super::tests::check_slack_tests::a_check_can_reach_only_the_two_slack_reads`
//! for this one; the connections themselves need a live service.

use async_trait::async_trait;

use super::PlanError;
use super::check_mail::{LiveMail, MailSource};
use super::check_slack::SlackSource;
use super::check_tick::{CheckPorts, post_error};
use crate::ask::daemon::{DaemonLauncher, post_to_thread};
use crate::ask::{AskOrigin, ThreadRef};
use crate::assistants::AssistantHome;
use crate::channels::accounts::ConfigAccountBinding;

/// The live mailbox, account list, Slack connection and check turn.
pub(crate) struct LiveChecks {
    launcher: DaemonLauncher,
}

impl LiveChecks {
    /// Ports whose check turn starts the ask daemon from this executable.
    pub(crate) fn current_exe() -> Result<Self, PlanError> {
        let launcher =
            DaemonLauncher::current_exe().map_err(|e| PlanError::Homes(e.to_string()))?;
        Ok(Self { launcher })
    }
}

#[async_trait]
impl CheckPorts for LiveChecks {
    fn mail(&self) -> &dyn MailSource {
        &LiveMail
    }

    fn account_ok(&self, home: &AssistantHome, account: &str) -> Result<(), String> {
        super::check_account::usable(home, &ConfigAccountBinding::for_home(home), account)
    }

    async fn slack(&self, home: &AssistantHome) -> Result<Box<dyn SlackSource>, String> {
        super::check_slack_live::connect(home).await
    }

    async fn post_check(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String> {
        let origin = AskOrigin::Check;
        post_to_thread(None, assistant, text, thread, origin, &self.launcher)
            .await
            .map_err(|e| post_error(&e))
    }
}
