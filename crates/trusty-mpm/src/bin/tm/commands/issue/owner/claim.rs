//! The claim step inside `tm issue transition <N> <in progress>` (#8250).
//!
//! Why: the in-progress state is set at the claim, and that verb is the only
//! part of the claim that was code. Checking, claiming and reading again here
//! means no session can set the state on an issue it does not hold.
//! What: [`transition`] is what the verb calls. For an in-progress target it
//! runs [`before_start`] first, whose error leaves the state alone.
//! Test: `claim_*` in `tests.rs`.

use crate::commands::issue::config::StateModel;
use crate::commands::issue::epic::backend::EpicBackend;
use crate::commands::issue::epic::hook::{HookedTransition, transition_with_tracker_sync};
use crate::commands::issue::ops;
use crate::commands::ticket::system::TicketSystem;

use super::lines::{Line, Scan, Who, scan};
use super::{Answer, Ctx, check, clean, is_in_progress};

/// `tm issue transition`, with the claim step before an in-progress target.
///
/// What: the edge is checked before the claim is posted, so a transition the
/// model refuses leaves no claim behind. Every other target is unchanged.
/// Test: `claim_refuses_an_owned_issue_and_posts_nothing_8250`,
/// `claim_posts_nothing_for_an_edge_the_model_refuses_8250`,
/// `claim_step_leaves_other_targets_alone_8250`.
pub(crate) fn transition<S: TicketSystem, B: EpicBackend>(
    sys: &S,
    epic: &B,
    ctx: &Ctx,
    model: &StateModel,
    issue: u64,
    to: &str,
    note: Option<&str>,
) -> anyhow::Result<HookedTransition> {
    if is_in_progress(to) {
        ops::check_transition(sys, model, issue, to, note)?;
        before_start(sys, ctx, issue, note)?;
    }
    transition_with_tracker_sync(sys, epic, model, issue, to, note)
}

/// Hold `issue` before its state changes, or refuse.
///
/// What: `mine` goes on. `free` posts the claim line and reads everything
/// again; the state may change only when that second answer is `mine`. When
/// another session's claim comes first in the comment list, this one posts the
/// withdrawal line. `owned` and `unclear` post nothing.
/// Test: `claim_refuses_an_owned_issue_and_posts_nothing_8250`,
/// `claim_refuses_an_unclear_issue_and_posts_nothing_8250`,
/// `claim_of_two_the_later_withdraws_8250`,
/// `claim_stops_when_the_second_read_fails_8250`.
fn before_start<S: TicketSystem>(
    sys: &S,
    ctx: &Ctx,
    issue: u64,
    note: Option<&str>,
) -> anyhow::Result<()> {
    let first = check(ctx, issue, None);
    match first.answer {
        Answer::Mine => return Ok(()),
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
    let today = chrono::Utc::now().format("%Y-%m-%d");
    let doing = note.and_then(|n| n.lines().map(str::trim).find(|l| !l.is_empty()));
    let doing = clean(doing.unwrap_or("work is starting"));
    let line = format!("Claimed by session {name} (id {id}), {today} — {doing}");
    // A line this command cannot read back would make the issue unclear.
    anyhow::ensure!(
        scan(&line) == Scan::Fixed(Line::Claimed(who)),
        "nothing was changed: session name `{}` does not fit the claim line",
        clean(name)
    );
    sys.comment(issue, &line)?;

    let second = check(ctx, issue, None);
    if second.answer == Answer::Mine {
        println!("claimed #{issue} for session {name} (id {id})");
        return Ok(());
    }
    if second.owner.is_some() && !second.i_hold {
        let line = format!("Withdrawn by session {name} (id {id}), {today}.");
        sys.comment(issue, &line)?;
        anyhow::bail!(
            "another claim came first; this one is withdrawn and the state is unchanged.\n{}",
            second.to_text()
        );
    }
    anyhow::bail!(
        "the claim is posted, but the read after it does not confirm it; the state is \
         unchanged. Run the same command again.\n{}",
        second.to_text()
    )
}
