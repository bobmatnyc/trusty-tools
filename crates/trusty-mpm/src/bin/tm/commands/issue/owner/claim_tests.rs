//! The end states of the claim step (#8250 B3). A child of `tests.rs`, so it
//! reuses that file's scripted world.
//!
//! Each failure returns an error, and the message says what is on the issue.

use super::*;

const WITHDRAWN: &str = "Withdrawn by session tm-alpha (id aaaaaaaa), ";

/// Run the claim step in a world with `broken` steps: the error and the writes.
fn broken(steps: &[&'static str]) -> (String, Vec<String>) {
    let mut world = World::new();
    world.broken = steps.to_vec();
    let error = world.transition(START).expect_err("a step is broken");
    (error.to_string(), world.writes.take())
}

/// REGRESSION (#8250): red without the second read. The other session's claim
/// is first in the list, also when it has this session's name.
#[test]
fn claim_of_two_the_later_withdraws_8250() {
    let twin = "Claimed by session tm-alpha (id bbbbbbbb), 2026-12-28.";
    for other in [BETA_CLAIM, twin] {
        let world = World::new();
        world.race.replace(Some(("beta-login", other)));
        world.transition(START).expect_err("the later claim stops");
        let writes = world.writes.borrow();
        assert_eq!(writes.len(), 2, "{writes:?}");
        assert!(writes[1].starts_with("Withdrawn by session tm-alpha (id aaaaaaaa), "));
        let mut winner = me();
        winner.id = Some("bbbbbbbb".to_string());
        let owner = world.check_as(&winner).owner.expect("one owner");
        assert_eq!(owner.id.as_deref(), Some("bbbbbbbb"));
    }
}

/// REGRESSION (#8250 B3): the claim stayed after a read that did not confirm it.
#[test]
fn claim_is_withdrawn_when_the_second_read_fails_8250() {
    for read in ["/comments", "ls-remote", "git log"] {
        let mut world = World::new();
        world.late.set(true);
        world.overrides = vec![(read, output(false, ""))];
        let error = world.transition(START).expect_err("not confirmed");
        // Unreadable comments cannot confirm the withdrawal (#8250 W1).
        let confirmed = error.to_string().contains("claim is withdrawn");
        assert_eq!(confirmed, read != "/comments", "{error}");
        assert_ne!(confirmed, error.to_string().contains("may still be there"));
        let writes = world.writes.borrow();
        assert_eq!(writes.len(), 2, "no state change: {writes:?}");
        assert!(writes[1].starts_with(WITHDRAWN), "{writes:?}");
    }
}

/// REGRESSION (#8250 B3): the claim stayed on an issue that did not move.
#[test]
fn claim_is_withdrawn_when_the_state_does_not_move_8250() {
    let (error, writes) = broken(&["label"]);
    assert!(error.contains("did not change"), "{error}");
    assert!(error.contains("claim is withdrawn"), "{error}");
    assert!(error.contains("label is broken"), "{error}");
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(writes[1].starts_with(WITHDRAWN), "{writes:?}");
    // A claim that this run did not post is not withdrawn.
    let mut world = World::new().says("alice", MY_CLAIM);
    world.broken = vec!["label"];
    let error = world.transition(START).expect_err("refused").to_string();
    assert!(error.contains("your earlier claim stays"), "{error}");
    assert!(world.writes.borrow().is_empty());
}

/// The label call may report an error after it took effect, and the audit
/// comment and the tracker sync come after the label.
#[test]
fn claim_stays_when_a_later_step_fails_8250() {
    for (step, title) in [
        ("label-late", "a thing"),
        ("tm issue transition", "a thing"),
        ("none", "[EPIC_7 PHASE_1] a thing"),
    ] {
        let mut world = World::new();
        world.broken = vec![step];
        world.title = title;
        let error = world.transition(START).expect_err("a step is broken");
        let error = error.to_string();
        assert!(error.contains("is now `status:in-progress`"), "{error}");
        assert!(error.contains("the claim stays"), "{error}");
        let writes = world.writes.borrow();
        assert!(!writes.iter().any(|w| w.starts_with("Withdrawn")), "{step}");
        assert_eq!(world.answer(), Answer::Mine, "{step}");
    }
}

#[test]
fn claim_and_state_are_unknown_when_the_state_is_unreadable_8250() {
    let mut world = World::new();
    // Every read of the issue after the claim fails, the transition's own too.
    world.broken = vec!["state read"];
    let error = world.transition(START).expect_err("unknown").to_string();
    assert!(error.contains("unknown whether it changed"), "{error}");
    assert!(error.contains(WITHDRAWN), "prints the line: {error}");
    assert_eq!(world.writes.borrow().len(), 1, "nothing more is posted");
}

#[test]
fn claim_withdrawal_that_fails_prints_the_line_8250() {
    let (error, writes) = broken(&["label", "Withdrawn"]);
    assert!(error.contains("claim is still there"), "{error}");
    assert!(error.lines().any(|l| l.starts_with(WITHDRAWN)), "{error}");
    assert_eq!(writes.len(), 1, "{writes:?}");
    // One that arrived in spite of its error is a withdrawal.
    let (error, _) = broken(&["label", "Withdrawn-late"]);
    assert!(error.contains("claim is withdrawn"), "{error}");
}

/// REGRESSION (#8250 W1): the equal withdrawal line of an earlier run the same
/// day made a failed withdrawal read as "withdrawn".
#[test]
fn claim_an_older_equal_withdrawal_does_not_count_8250() {
    let earlier_run = || {
        let mut world = World::new();
        world.broken = vec!["label"];
        world.transition(START).expect_err("claimed and withdrawn");
        assert_eq!(world.writes.borrow().len(), 2);
        world
    };
    let mut world = earlier_run();
    world.broken = vec!["label", "Withdrawn"];
    let error = world.transition(START).expect_err("refused").to_string();
    assert!(!error.contains("claim is withdrawn"), "{error}");
    assert!(error.contains("claim is still there"), "{error}");
    assert!(error.lines().any(|l| l.starts_with(WITHDRAWN)), "{error}");
    // The equal claim line does not stand for a claim that never arrived.
    let mut world = earlier_run();
    world.broken = vec!["Claimed"];
    let error = world.transition(START).expect_err("refused").to_string();
    assert!(error.contains("nothing was changed"), "{error}");
    assert_eq!(world.writes.borrow().len(), 2, "nothing more is posted");
}

/// REGRESSION (#8250 W2): the withdrawal of one run ended the claim that
/// another run of the session had posted before it.
#[test]
fn claim_keeps_an_earlier_claim_of_the_session_8250() {
    for steps in [vec!["label"], vec!["label", "Claimed-late"]] {
        let mut world = World::new();
        world.race.replace(Some(("alice", MY_CLAIM)));
        world.broken = steps;
        let error = world.transition(START).expect_err("refused").to_string();
        assert!(error.contains("posts no withdrawal"), "{error}");
        assert_eq!(world.writes.borrow().len(), 1, "only the claim is posted");
        assert_eq!(world.answer(), Answer::Mine, "the earlier claim stays");
    }
}

#[test]
fn claim_that_arrived_despite_an_error_goes_on_8250() {
    let mut world = World::new();
    world.broken = vec!["Claimed-late"];
    world.transition(START).expect("the claim is there");
    assert_eq!(world.answer(), Answer::Mine);
}

#[test]
fn claim_post_that_fails_changes_nothing_8250() {
    let (error, writes) = broken(&["Claimed"]);
    assert!(error.contains("nothing was changed"), "{error}");
    assert!(writes.is_empty(), "{writes:?}");
    // The comments cannot be read after the error: both are named unknown.
    let mut world = World::new();
    world.broken = vec!["Claimed-late"];
    world.late.set(true);
    world.overrides = vec![("/comments", output(false, ""))];
    let error = world.transition(START).expect_err("unknown").to_string();
    assert!(error.contains("unknown whether the claim is on"), "{error}");
    assert!(error.contains(WITHDRAWN), "{error}");
}

/// The audit comment repeats the note, so such a line would make the issue
/// unclear for everyone (#8250 B5).
#[test]
fn claim_refuses_a_note_that_reads_as_an_ownership_line_8250() {
    for note in [
        "confirmed by the owner: a fix",
        "a fix\nClaimed by session tm-beta, 2026-12-28.",
        "Withdrawn work is back",
    ] {
        let world = World::new();
        let error = world.start_with(note).expect_err("refused").to_string();
        assert!(error.contains("nothing was changed"), "{error}");
        assert!(world.writes.borrow().is_empty(), "{note}");
    }
}

#[test]
fn claim_repeated_on_my_issue_is_a_no_op_8250() {
    let world = World::new();
    world.transition(START).expect("claimed");
    let before = world.writes.borrow().len();
    world.transition(START).expect("exit 0 again");
    assert_eq!(
        world.writes.borrow().len(),
        before,
        "nothing more is written"
    );
}

#[test]
fn claim_posts_nothing_for_an_edge_the_model_refuses_8250() {
    let mut world = World::new();
    world.labels = vec!["status:merged"];
    world.transition(START).expect_err("no such edge");
    assert!(world.writes.borrow().is_empty());
}

#[test]
fn claim_step_leaves_other_targets_alone_8250() {
    let mut world = World::new().says("beta-login", BETA_CLAIM);
    world.labels = vec!["status:in-progress"];
    world
        .transition("status:coded")
        .expect("not the claim step");
    assert_eq!(world.writes.borrow()[0], "label status:coded");
    assert!(world.calls.borrow().is_empty(), "no ownership read");
}
