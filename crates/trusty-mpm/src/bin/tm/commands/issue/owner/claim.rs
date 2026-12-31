//! The claim step inside `tm issue transition <N> <in progress>` (#8250).
//!
//! Why: the in-progress state is set at the claim, and that verb is the only
//! part of the claim that was code. Checking, claiming and reading again here
//! means no session can set the state on an issue it does not hold.
//! What: [`transition`] is what the verb calls. For an in-progress target it
//! runs [`before_start`] first, whose error leaves the state alone. A claim
//! that this run posted does not stay when the state does not move.
//! Test: `claim_*` in `tests.rs` and `claim_tests.rs`.

use crate::commands::issue::config::StateModel;
use crate::commands::issue::epic::backend::EpicBackend;
use crate::commands::issue::epic::hook::{HookedTransition, transition_with_tracker_sync};
use crate::commands::issue::ops;
use crate::commands::issue::state::{CurrentState, StateMachine};
use crate::commands::ticket::system::TicketSystem;

use super::ledger::{self, Ledger};
use super::lines::{CONFIRMED, Line, Scan, Who, resembles, scan};
use super::reads::{self, Comment};
use super::{Answer, Ctx, check, clean, is_in_progress};

/// A claim that this run posted.
struct Posted {
    /// `session <name> (id <id>)`.
    session: String,
    /// The short id.
    id: String,
    /// The claim line.
    line: String,
    /// The line that ends it.
    withdrawal: String,
}

/// The fixed claim line, dated today.
pub(super) fn line(name: &str, id: &str, doing: &str) -> String {
    format!("Claimed by session {name} (id {id}), {} — {doing}", today())
}

fn today() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

/// `tm issue transition`, with the claim step before an in-progress target.
///
/// What: the edge is checked before the claim is posted, so a transition the
/// model refuses leaves no claim behind. Every other target is unchanged.
/// Test: `claim_refuses_an_owned_issue_and_posts_nothing_8250`,
/// `claim_posts_nothing_for_an_edge_the_model_refuses_8250`,
/// `claim_step_leaves_other_targets_alone_8250`,
/// `claim_repeated_on_my_issue_is_a_no_op_8250`.
pub(crate) fn transition<S: TicketSystem, B: EpicBackend>(
    sys: &S,
    epic: &B,
    ctx: &Ctx,
    model: &StateModel,
    issue: u64,
    to: &str,
    note: Option<&str>,
) -> anyhow::Result<HookedTransition> {
    if !is_in_progress(to) {
        return transition_with_tracker_sync(sys, epic, model, issue, to, note);
    }
    ops::check_transition(sys, model, issue, to, note)?;
    plain_note(note.unwrap_or_default())?;
    let posted = before_start(sys, ctx, issue, note)?;
    match transition_with_tracker_sync(sys, epic, model, issue, to, note) {
        Ok(done) => {
            if let Some(claim) = posted {
                println!("claimed #{issue} for {}", claim.session);
            }
            Ok(done)
        }
        Err(e) => {
            let end = end_state(sys, ctx, model, issue, to, posted.as_ref());
            Err(anyhow::anyhow!("{end}\nThe error was: {e:#}"))
        }
    }
}

/// Refuse a note that a later check would read as an ownership line.
///
/// Test: `claim_refuses_a_note_that_reads_as_an_ownership_line_8250`.
fn plain_note(note: &str) -> anyhow::Result<()> {
    let confirms = |l: &str| l.trim().to_lowercase().starts_with(CONFIRMED.trim_end());
    anyhow::ensure!(
        !note.lines().any(|l| resembles(l) || confirms(l)),
        "nothing was changed: a line of --note starts like a claim, withdrawal, handoff or \
         confirmation. Such a line is its own comment on the issue; say what is in flight instead"
    );
    Ok(())
}

/// What is on the issue after a failed state change, in plain words.
///
/// Why: a claim must not stay on an issue whose state did not move (#8250 B3).
/// What: reads the state again. Moved: the claim stays. Not moved: a claim of
/// this run is withdrawn. Unreadable: both are unknown and nothing is posted.
/// Test: `claim_is_withdrawn_when_the_state_does_not_move_8250`,
/// `claim_stays_when_a_later_step_fails_8250`,
/// `claim_and_state_are_unknown_when_the_state_is_unreadable_8250`.
fn end_state<S: TicketSystem>(
    sys: &S,
    ctx: &Ctx,
    model: &StateModel,
    issue: u64,
    to: &str,
    posted: Option<&Posted>,
) -> String {
    let Ok(now) = sys.validate(issue) else {
        let withdraw = posted.map(|claim| {
            format!(
                " If the state is not `{to}`, post this line as a new comment on #{issue}:\n{}",
                claim.withdrawal
            )
        });
        return format!(
            "the state of #{issue} cannot be read, so it is unknown whether it changed and \
             whether the claim is right; the claim is still there. Run `tm issue current \
             {issue}`.{}",
            withdraw.unwrap_or_default()
        );
    };
    let moved = match StateMachine::new(model).resolve_current_state(&now.labels, now.open) {
        CurrentState::One(state) => state == to,
        CurrentState::Many(states) => states.contains(&to),
        CurrentState::None => false,
    };
    match posted {
        _ if moved => format!(
            "the state of #{issue} is now `{to}` and the claim stays, but a later step failed"
        ),
        Some(claim) => format!(
            "the state of #{issue} did not change; {}",
            withdraw(sys, ctx, issue, claim)
        ),
        None => format!("the state of #{issue} did not change; your earlier claim stays"),
    }
}

/// Every comment of the issue, read now.
fn comments(ctx: &Ctx, issue: u64) -> Result<Vec<Comment>, String> {
    let path = format!("repos/{{owner}}/{{repo}}/issues/{issue}/comments?per_page=100");
    let text = reads::read(ctx, "gh", &["api", "--paginate", &path], "the comments")?;
    let pages = serde_json::Deserializer::from_str(&text)
        .into_iter::<Vec<serde_json::Value>>()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "the comments could not be parsed".to_string())?;
    pages
        .iter()
        .flatten()
        .map(|c| {
            Some(Comment {
                login: c["user"]["login"].as_str().map(str::to_string),
                body: c["body"].as_str()?.to_string(),
                url: None,
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| "the comments could not be parsed".to_string())
}

/// Index of the newest comment that is this run's claim line.
fn newest(all: &[Comment], claim: &Posted) -> Option<usize> {
    all.iter().rposition(|c| c.body.trim() == claim.line)
}

/// [`newest`], unless a later withdrawal or handoff of this session ended it.
///
/// Why: an equal claim and withdrawal of an earlier run the same day must not
/// stand for the lines of this run (#8250 W1).
fn standing(all: &[Comment], claim: &Posted) -> Option<usize> {
    let at = newest(all, claim)?;
    let ends = |c: &Comment| match scan(&c.body) {
        Scan::Fixed(Line::Withdrawn(who) | Line::HandedOff { from: who, .. }) => {
            who.id.as_deref() == Some(claim.id.as_str())
        }
        _ => false,
    };
    (!all[at + 1..].iter().any(ends)).then_some(at)
}

/// Whether `ledger` names this session as the holder.
fn holds(ledger: &Ledger, claim: &Posted) -> bool {
    let id = ledger.holder.as_ref().and_then(|h| h.id.as_deref());
    ledger.doubt.is_none() && id == Some(claim.id.as_str())
}

/// Post the withdrawal of this run's claim, and say how that ended.
///
/// Why: a withdrawal ends the claim of the whole session, not of one run, and
/// a post that reports success or an error proves neither (#8250 W1, W2).
/// What: posts nothing when the session also holds the issue without this run's
/// claim. Otherwise it posts, and says "withdrawn" only when a fresh read shows
/// that this run's claim is ended and the session does not hold the issue.
/// Test: `claim_an_older_equal_withdrawal_does_not_count_8250`,
/// `claim_keeps_an_earlier_claim_of_the_session_8250`,
/// `claim_withdrawal_that_fails_prints_the_line_8250`.
fn withdraw<S: TicketSystem>(sys: &S, ctx: &Ctx, issue: u64, claim: &Posted) -> String {
    let mut seen = None;
    if let Ok(all) = comments(ctx, issue) {
        seen = standing(&all, claim);
        if holds(&ledger::read(&all[..seen.unwrap_or(all.len())]), claim) {
            return "this run posts no withdrawal, because another claim of this session is on \
                    the issue; that claim stays"
                .to_string();
        }
    }
    let line = &claim.withdrawal;
    let posted = sys.comment(issue, line);
    let after = comments(ctx, issue);
    let ended = after.as_ref().is_ok_and(|all| {
        let now = ledger::read(all);
        let at = newest(all, claim);
        now.doubt.is_none()
            && !holds(&now, claim)
            && at.is_some()
            && at >= seen
            && standing(all, claim).is_none()
    });
    if ended && (posted.is_ok() || seen.is_some()) {
        return "this run's claim is withdrawn".to_string();
    }
    let there = after.is_ok_and(|all| standing(&all, claim).is_some());
    let state = match posted {
        Err(e) if there => {
            format!("the withdrawal failed ({e:#}), so this run's claim is still there")
        }
        Err(e) => format!("the withdrawal failed ({e:#}), so this run's claim may still be there"),
        Ok(()) => "the withdrawal is posted, but a read after it does not confirm it, so this \
                   run's claim may still be there"
            .to_string(),
    };
    format!(
        "{state}. If no such line follows the claim, post this line as a new comment on \
         #{issue}:\n{line}"
    )
}

/// Hold `issue` before its state changes, or refuse.
///
/// What: `mine` goes on and posts nothing. `free` posts the claim line and
/// reads everything again; the state may change only when that second answer is
/// `mine`, and otherwise the claim is withdrawn. `owned` and `unclear` post
/// nothing. A post that reports an error is looked up before it counts as
/// failed. Returns the claim, when this run posted one.
/// Test: `claim_refuses_an_owned_issue_and_posts_nothing_8250`,
/// `claim_refuses_an_unclear_issue_and_posts_nothing_8250`,
/// `claim_of_two_the_later_withdraws_8250`,
/// `claim_is_withdrawn_when_the_second_read_fails_8250`,
/// `claim_that_arrived_despite_an_error_goes_on_8250`,
/// `claim_post_that_fails_changes_nothing_8250`.
fn before_start<S: TicketSystem>(
    sys: &S,
    ctx: &Ctx,
    issue: u64,
    note: Option<&str>,
) -> anyhow::Result<Option<Posted>> {
    let first = check(ctx, issue, None);
    match first.answer {
        Answer::Mine => return Ok(None),
        Answer::Free => {}
        Answer::Owned | Answer::Unclear => {
            anyhow::bail!("nothing was changed.\n{}", first.to_text())
        }
    }
    let (Some(name), Some(id)) = (&ctx.me.name, &ctx.me.id) else {
        anyhow::bail!(
            "nothing was changed: #{issue} is free, but a claim needs a session name and id; \
             set $TM_SESSION_NAME or run inside tmux"
        );
    };
    let who = Who {
        name: name.clone(),
        id: Some(id.clone()),
    };
    let doing = note.and_then(|n| n.lines().map(str::trim).find(|l| !l.is_empty()));
    let line = line(name, id, clean(doing.unwrap_or("work is starting")).trim());
    // A line this command cannot read back would make the issue unclear.
    let fixed = Line::Claimed {
        who,
        confirmed: false,
    };
    anyhow::ensure!(
        scan(&line) == Scan::Fixed(fixed),
        "nothing was changed: session name `{}` does not fit the claim line",
        clean(name)
    );
    let claim = Posted {
        session: format!("session {name} (id {id})"),
        id: id.clone(),
        line: line.clone(),
        withdrawal: format!("Withdrawn by session {name} (id {id}), {}.", today()),
    };
    if let Err(e) = sys.comment(issue, &line) {
        match reads::has_comment(ctx, issue, &line) {
            // An equal line that is already ended is from an earlier run.
            Ok(true) if !comments(ctx, issue).is_ok_and(|c| standing(&c, &claim).is_none()) => {}
            Ok(_) => anyhow::bail!(
                "nothing was changed: the claim could not be posted and is not on #{issue}: {e:#}"
            ),
            Err(why) => anyhow::bail!(
                "the state is unchanged, but it is unknown whether the claim is on #{issue}: \
                 posting it failed ({e:#}) and {why}. If the claim is there, post this line as \
                 a new comment:\n{}",
                claim.withdrawal
            ),
        }
    }
    let second = check(ctx, issue, None);
    if second.answer == Answer::Mine {
        return Ok(Some(claim));
    }
    let why = if second.owner.is_some() && !second.i_hold {
        "another claim came first"
    } else {
        "the read after the claim does not confirm it"
    };
    anyhow::bail!(
        "{why}; the state of #{issue} is unchanged; {}\n{}",
        withdraw(sys, ctx, issue, &claim),
        second.to_text()
    )
}
