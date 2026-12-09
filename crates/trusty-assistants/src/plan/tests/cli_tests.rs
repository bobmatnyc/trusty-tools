//! `ta plan` argv parsing (#12835).
//! Test: this file IS the test.

use super::argv;
use crate::plan::PlanError;
use crate::plan::cli::{rule_from, scan};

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
