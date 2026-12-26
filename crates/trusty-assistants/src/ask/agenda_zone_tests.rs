//! Agenda time-zone tests (#14036): the order of the sources and the reason
//! each one gives when it has no zone. Synthetic data only.
//! Test: this module IS the test.

use serde_json::json;

use super::*;

const OWN: &str = "calendar:own";
const OWNER: &str = "calendar:owner";

/// Argument, own, owner, profile: the first zone wins, the profile is read
/// only when it is reached, and the sources passed over keep their reasons.
#[test]
fn the_first_source_with_a_zone_wins_and_the_rest_are_named() {
    let none = || Err::<Tz, String>("none".to_string());
    let unread = || -> Result<Tz, String> { panic!("the profile must not be read") };

    let both = vec![(OWN, Ok(Tz::Europe__Berlin)), (OWNER, Ok(Tz::Asia__Tokyo))];
    let picked = pick_zone(Some(Tz::UTC), both.clone(), unread).expect("argument");
    assert_eq!((picked.zone, picked.source), (Tz::UTC, FROM_ARGUMENT));
    let picked = pick_zone(None, both, unread).expect("own");
    assert_eq!((picked.zone, picked.source), (Tz::Europe__Berlin, OWN));
    assert!(picked.passed_over.is_empty());

    let owner_only = vec![(OWN, none()), (OWNER, Ok(Tz::Asia__Tokyo))];
    let picked = pick_zone(None, owner_only, unread).expect("owner");
    assert_eq!((picked.zone, picked.source), (Tz::Asia__Tokyo, OWNER));
    assert_eq!(picked.passed_over, [(OWN, "none".to_string())]);

    let neither = vec![(OWN, none()), (OWNER, none())];
    let picked = pick_zone(None, neither, || Ok(Tz::America__New_York)).expect("profile");
    assert_eq!(
        (picked.zone, picked.source),
        (Tz::America__New_York, FROM_PROFILE)
    );
    assert_eq!(picked.passed_over.len(), 2);
}

/// No zone at all: the refusal names every source and asks for `time_zone`.
#[test]
fn no_zone_anywhere_names_every_source() {
    let calendars = vec![
        (OWN, Err("first reason".to_string())),
        (OWNER, Err("second reason".to_string())),
    ];
    let refusal =
        pick_zone(None, calendars, || Err("third reason".to_string())).expect_err("refused");
    for part in [
        "calendar:own: first reason",
        "calendar:owner: second reason",
        "owner_profile: third reason",
        "give `time_zone`",
    ] {
        assert!(refusal.contains(part), "{part}: {refusal}");
    }
}

/// A failed read, no zone and a zone that does not parse are three reasons,
/// and the calendar's own text is not repeated.
#[test]
fn a_failed_read_a_missing_zone_and_a_bad_zone_read_differently() {
    let failed = listing_zone(&Err(BackendError::Request)).expect_err("failed");
    assert!(failed.starts_with("read failed"), "{failed}");
    for body in [
        json!({"items": []}),
        json!({"timeZone": null}),
        json!({"timeZone": " "}),
    ] {
        let none = listing_zone(&Ok(body)).expect_err("none");
        assert!(none.contains("was read but gives no time zone"), "{none}");
    }
    let bad = listing_zone(&Ok(json!({"timeZone": "Mars/Base"}))).expect_err("bad");
    assert!(bad.contains("not an IANA name"), "{bad}");
    assert!(!bad.contains("Mars"), "{bad}");
    let good = listing_zone(&Ok(json!({"timeZone": "Asia/Tokyo"})));
    assert_eq!(good, Ok(Tz::Asia__Tokyo));
}

/// Every way the profile gives no zone has its own reason; none shows a path.
#[test]
fn each_profile_without_a_zone_says_why() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("user.toml");
    assert_eq!(
        profile_zone(None),
        Err("no home directory resolves".to_string())
    );
    assert_eq!(
        profile_zone(Some(&path)),
        Err("no profile is set".to_string())
    );
    // A directory in the file's place cannot be read.
    assert_eq!(
        profile_zone(Some(dir.path())),
        Err("the profile could not be read".to_string())
    );
    let base = "name = \"Sample\"\ncreated_at = \"\"\n";
    for (text, expected) in [
        (
            "not toml".to_string(),
            Err("the profile could not be read".to_string()),
        ),
        (
            base.to_string(),
            Err("the profile gives no time zone".to_string()),
        ),
        (
            format!("{base}timezone = \"Mars/Base\"\n"),
            Err("the profile gives a time zone that is not an IANA name".to_string()),
        ),
        (
            format!("{base}timezone = \"Asia/Tokyo\"\n"),
            Ok(Tz::Asia__Tokyo),
        ),
    ] {
        std::fs::write(&path, &text).expect("write");
        assert_eq!(profile_zone(Some(&path)), expected, "{text}");
    }
}
