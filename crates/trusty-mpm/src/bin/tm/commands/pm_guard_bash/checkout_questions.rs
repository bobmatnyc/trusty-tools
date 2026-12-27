//! Every checkout a command asks the daemon about.
//!
//! Why: the HEAD-move and docs-commit rules allow a command only when no other
//! writer holds the checkout. One command can act in several checkouts, and
//! each reading of its bodies can find another one, so one question is not
//! enough: the checkout nobody asked about may be the busy one.
//! What: [`every_question`] collects the questions of all readings. A refusal
//! in any of them wins. [`Questions`] asks them: each once in a hook call, and
//! no more than fit into its deadline.
//! Test: `checkout_questions_tests.rs`, `every_checkout_*` in
//! `tests/tm_hook_command_forms_14108.rs`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;
use trusty_mpm::daemon::delegation_routes::TREE_HOLDERS_MARKER;
use trusty_mpm::daemon::services::delegation_records::DelegationRecordView;

use super::body_reading;
use crate::commands::pm_guard_dispatch::{
    SHARED_TREE_ROUTE, SharedTreeReply, post_shared_tree, writers_in,
};
use crate::commands::pm_guard_dispatch_deny::records_in;

/// A HEAD move to ask about: the verb, its directory, the checkout root.
pub(crate) type HeadMove = (String, PathBuf, PathBuf);

/// A docs-only commit to ask about: the checkout root and the query keys.
pub(crate) type DocsCommit = (PathBuf, [PathBuf; 2]);

/// The most questions asked for one command. Each may wait for the daemon;
/// [`Questions`] bounds the time of all of them.
const MAX_QUESTIONS: usize = 8;

/// The distinct questions `judge` has for `command` over the body readings, or
/// the first refusal; past [`MAX_QUESTIONS`] a refusal too.
///
/// #14108: a brace read as an argument used to add a refusal only, so what that
/// reading alone found went unasked.
/// Test: `the_questions_of_every_reading_are_kept`, `a_refusal_ends_the_questions`,
/// `more_questions_than_the_hook_can_ask_are_refused`.
pub(super) fn every_question<Q: PartialEq>(
    command: &str,
    judge: impl Fn() -> Result<Vec<Q>, String>,
) -> Result<Vec<Q>, String> {
    let mut asked: Vec<Q> = Vec::new();
    let mut add = |found: Vec<Q>| {
        for question in found {
            if !asked.contains(&question) {
                asked.push(question);
            }
        }
    };
    add(judge()?);
    if let Some(found) = body_reading::in_bodies(command, || Some(judge())) {
        add(found?);
    }
    if let Some(found) = body_reading::in_operands(command, || Some(judge())) {
        add(found?);
    }
    if asked.len() > MAX_QUESTIONS {
        return Err(format!(
            "this command moves or commits to more than {MAX_QUESTIONS} main checkouts, and the \
             guard must ask about each whether another session is writing in it. Split it into \
             several calls."
        ));
    }
    Ok(asked)
}

/// The time after which no new question is asked in one hook call.
///
/// Why: the guard decides at `pm_guard_refusal::GUARD_DEADLINE`, eight seconds,
/// whatever it waits for. One question waits two seconds at most, so the last
/// one ends five seconds in, and the rules behind the questions still run.
const ASKING: Duration = Duration::from_secs(3);

/// Why a checkout nobody was asked about is refused.
const UNASKED_REASON: &str = "this command acts in several checkouts, and the daemon answers too \
     slowly for the guard to ask about each of them whether another session is writing in it. \
     Split it into several calls, or restart the daemon with `tm restart`.";

/// Asks the daemon who writes in a checkout, for all rules and all readings of
/// one hook call.
///
/// Why (#14108): several rules ask, and each reading of a command asks again. A
/// daemon that does not answer then uses up the deadline of the guard.
/// What: a question asked before gets its first answer, also when that was
/// none. After [`ASKING`] no new one is sent, and [`Self::ask`] is an `Err`.
/// Test: `a_question_is_asked_once`, `no_question_is_asked_after_the_time`,
/// `a_checkout_is_asked_about_once` and
/// `a_silent_daemon_does_not_use_up_the_time_of_the_guard` in
/// `tests/tm_hook_command_forms_14108.rs`.
pub(crate) struct Questions<'a> {
    pub(super) url: &'a str,
    session_id: &'a str,
    /// Whether every session counted, the directory, and the reply.
    known: Vec<(bool, PathBuf, SharedTreeReply)>,
    /// The time spent waiting for replies.
    spent: Duration,
}

impl<'a> Questions<'a> {
    pub(crate) fn new(url: &'a str, session_id: &'a str) -> Self {
        Self {
            url,
            session_id,
            known: Vec::new(),
            spent: Duration::ZERO,
        }
    }

    /// The reply to who writes in `dir`: any session with `holders`, else any
    /// other session. `Err` when there is no time left to ask.
    pub(super) async fn ask(
        &mut self,
        holders: bool,
        dir: &Path,
        payload: &Value,
    ) -> Result<SharedTreeReply, String> {
        let seen = self
            .known
            .iter()
            .find(|(all, known, _)| *all == holders && known == dir);
        if let Some((_, _, reply)) = seen {
            return Ok(reply.clone());
        }
        if self.spent >= ASKING {
            return Err(UNASKED_REASON.to_owned());
        }
        let mut marked = payload.clone();
        if let Some(object) = marked.as_object_mut().filter(|_| holders) {
            object.insert(TREE_HOLDERS_MARKER.to_string(), Value::Bool(true));
        }
        let started = Instant::now();
        let reply =
            post_shared_tree(self.url, self.session_id, dir, &marked, SHARED_TREE_ROUTE).await;
        self.spent += started.elapsed();
        self.known.push((holders, dir.to_owned(), reply.clone()));
        Ok(reply)
    }

    /// The other sessions' writers in any of `dirs`, and their records.
    ///
    /// Why (ADR-0048 decision 10): a HEAD move or a docs commit takes no
    /// directory, so this only asks; the route claims nothing for a `Bash` call.
    /// Both the checkout root and the command's directory are keys, as a record
    /// may name either (#5769).
    /// What: stops at the first answer that names a writer. This is the
    /// FAIL-OPEN reader: a reply that is no answer counts as nobody, because a
    /// wrong allow costs the operator's own `git merge` (#5923, ADR-0057). The
    /// linked-worktree rule reads its replies itself and fails closed. `Err` is
    /// a refusal: a question there was no time to ask.
    /// Test: `pm_guard_allows_a_merge_when_the_daemon_is_unreachable`,
    /// `head_move_query_asks_the_checkout_root_and_the_command_directory` in
    /// `tests/tm_hook_pm_guard.rs`.
    pub(crate) async fn writers_in(
        &mut self,
        dirs: &[&Path],
        payload: &Value,
    ) -> Result<(Vec<String>, Vec<DelegationRecordView>), String> {
        for dir in dirs {
            if let SharedTreeReply::Answered(body) = self.ask(false, dir, payload).await? {
                let live = writers_in(&body);
                if !live.is_empty() {
                    return Ok((live, records_in(&body)));
                }
            }
        }
        Ok((Vec::new(), Vec::new()))
    }
}

#[cfg(test)]
#[path = "checkout_questions_tests.rs"]
mod tests;
