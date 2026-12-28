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

use super::lines::{CONFIRMED, Line, Scan, Who, resembles, scan};
use super::{Answer, Ctx, check, clean, is_in_progress, reads};

/// A claim that this run posted.
struct Posted {
    /// `session <name> (id <id>)`.
    session: String,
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

/// Post the withdrawal of this run's claim, and say how that ended.
///
/// Test: `claim_withdrawal_that_fails_prints_the_line_8250`.
fn withdraw<S: TicketSystem>(sys: &S, ctx: &Ctx, issue: u64, claim: &Posted) -> String {
    let line = &claim.withdrawal;
    match sys.comment(issue, line) {
        Err(e) if !matches!(reads::has_comment(ctx, issue, line), Ok(true)) => format!(
            "the withdrawal failed ({e:#}), so this run's claim is still there. Post this line \
             as a new comment on #{issue}:\n{line}"
        ),
        _ => "this run's claim is withdrawn".to_string(),
    }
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
        withdrawal: format!("Withdrawn by session {name} (id {id}), {}.", today()),
    };
    if let Err(e) = sys.comment(issue, &line) {
        match reads::has_comment(ctx, issue, &line) {
            Ok(true) => {}
            Ok(false) => anyhow::bail!(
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
