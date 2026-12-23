//! `ta plan` argv parsing (#12835).
//! Test: this file IS the test.

use super::argv;
use crate::plan::PlanError;
use crate::plan::cli::{origin_thread_from, rule_from, scan};

#[test]
fn flags_take_their_values_verbatim() {
    let flags = scan(&argv(&[
        "--instruction",
        "--help me",
        "--weekly",
        "Mon",
        "09:00",
        "--json",
    ]))
    .expect("scan");
    assert_eq!(flags.values["--instruction"], argv(&["--help me"]));
    assert_eq!(flags.values["--weekly"], argv(&["Mon", "09:00"]));
    assert!(flags.switches.contains("--json"));
    assert!(flags.positional.is_empty());

    for bad in [
        argv(&["--frequency", "x"]),
        argv(&["--tz", "UTC", "--tz", "UTC"]),
        argv(&["--monthly", "3"]),
        argv(&["--assistant"]),
    ] {
        assert!(
            matches!(scan(&bad), Err(PlanError::Usage(_))),
            "{bad:?} must be a usage error"
        );
    }
}

#[test]
fn exactly_one_rule_is_required() {
    let none = scan(&argv(&["--tz", "UTC"])).expect("scan");
    assert!(matches!(rule_from(&none), Err(PlanError::Usage(_))));
    let two = scan(&argv(&["--hourly", "--daily", "09:00"])).expect("scan");
    assert!(matches!(rule_from(&two), Err(PlanError::Usage(_))));
}

// See #13112: the thread link is 1 to 64 of [A-Za-z0-9_-], else a usage error.
#[test]
fn origin_thread_must_be_a_short_safe_id() {
    let absent = scan(&argv(&["--hourly"])).expect("scan");
    assert_eq!(origin_thread_from(&absent).expect("absent"), None);
    let longest = "a".repeat(64);
    for good in ["thr_0123456789abcdef", "A-z_9", "x", longest.as_str()] {
        let flags = scan(&argv(&["--origin-thread", good])).expect("scan");
        assert_eq!(
            origin_thread_from(&flags).expect(good).as_deref(),
            Some(good)
        );
    }
    let too_long = "a".repeat(65);
    for bad in [
        "",
        "thr 1",
        "thr/1",
        "../x",
        "thr.1",
        "é",
        too_long.as_str(),
    ] {
        let flags = scan(&argv(&["--origin-thread", bad])).expect("scan");
        assert!(
            matches!(origin_thread_from(&flags), Err(PlanError::Usage(_))),
            "{bad:?} must be refused"
        );
    }
}
