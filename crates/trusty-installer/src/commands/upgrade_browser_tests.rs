//! Tests for `upgrade_browser.rs` (#14979).

use super::*;
use crate::commands::stable_set::stable_set;

fn row(member: &str) -> UpgradeOutcome {
    UpgradeOutcome {
        member: member.to_owned(),
        ok: true,
        detail: String::new(),
        shadow_ok: true,
        shadow_detail: String::new(),
        service_ok: true,
        service_detail: String::new(),
        installed: None,
        applied: None,
        size_bytes: 0,
    }
}

/// Why: the rerun after an interrupted upgrade has nothing to upgrade, and it
/// is the run that must find the old broker.
/// What: a clean "nothing to do" and an applied run of other members owe the
/// look. A declined, unconfirmed or unchecked run, a run that upgraded the
/// browser itself, and a scope without the browser do not.
/// Test: This is the test.
#[test]
fn only_a_run_that_may_change_things_looks_at_the_broker() {
    let all = stable_set();
    let idle = |status| UpgradeReport::non_applying(status, vec![]);
    assert!(owed(&idle("nothing_to_do"), &all));
    assert!(owed(
        &UpgradeReport::applied(vec![], vec![row("trusty-search")]),
        &all
    ));
    for status in ["declined", "needs_confirmation", "could_not_check"] {
        assert!(!owed(&idle(status), &all), "{status}");
    }
    let own_row = UpgradeReport::applied(vec![], vec![row(MEMBER)]);
    assert!(!owed(&own_row, &all));
    let others: Vec<_> = all.into_iter().filter(|m| m.crate_name != MEMBER).collect();
    assert!(!owed(&idle("nothing_to_do"), &others));
}

/// What: a good step leaves "nothing to do" with exit 0. A failed one adds the
/// browser's row with its line, and the run exits 2.
/// Test: This is the test.
#[test]
fn a_broker_that_stays_old_makes_the_upgrade_fail() {
    let idle = || UpgradeReport::non_applying("nothing_to_do", vec![]);
    let good = fold(idle(), Step::quiet());
    assert_eq!((good.status, good.exit_code()), ("nothing_to_do", 0));
    assert!(good.members.is_empty());

    let failed = fold(
        idle(),
        Step {
            ok: false,
            line: "the broker is NOT shown to run the installed version".to_owned(),
        },
    );
    assert_eq!(failed.exit_code(), 2);
    assert!(!failed.all_ok);
    assert!(failed.members[0].detail.contains("NOT shown"));
}
