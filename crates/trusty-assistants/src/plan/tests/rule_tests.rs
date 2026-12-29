//! Rule parsing, zones and the next-run computation (#12835).
//! Test: this file IS the test.

use chrono::{DateTime, Datelike, Duration, NaiveTime, Utc, Weekday};
use chrono_tz::Tz;

use super::{argv, local, utc};
use crate::plan::PlanError;
use crate::plan::cli::{rule_from, scan};
use crate::plan::rule::{
    Rule, Schedule, next_run, parse_clock, parse_every, parse_month_day, parse_once, parse_weekday,
    parse_zone, resolve_local, resolve_zone,
};

const NY: Tz = chrono_tz::America::New_York;

fn hm(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).expect("clock")
}

fn schedule(rule: Rule, tz: Tz, anchor: DateTime<Utc>) -> Schedule {
    Schedule { rule, tz, anchor }
}

/// The first `n` slots after `after`.
fn slots(s: &Schedule, after: DateTime<Utc>, n: usize) -> Vec<DateTime<Utc>> {
    let mut out = Vec::new();
    let mut t = after;
    for _ in 0..n {
        let Some(next) = next_run(s, t) else { break };
        assert!(next > t, "next_run must move forward");
        out.push(next);
        t = next;
    }
    out
}

#[test]
fn every_rule_form_parses_and_round_trips() {
    let cases: Vec<(Vec<&str>, Rule, &str, &str)> = vec![
        (
            vec!["--once", "2031-01-15T09:30"],
            Rule::Once {
                at: local(2031, 1, 15, 9, 30),
            },
            r#"{"kind":"once","at":"2031-01-15T09:30"}"#,
            "once at 2031-01-15 09:30",
        ),
        (
            vec!["--every", "15m"],
            Rule::Every { secs: 900 },
            r#"{"kind":"every","secs":900}"#,
            "every 15m",
        ),
        (
            vec!["--every", "2h"],
            Rule::Every { secs: 7200 },
            r#"{"kind":"every","secs":7200}"#,
            "every 2h",
        ),
        (
            vec!["--hourly"],
            Rule::Hourly,
            r#"{"kind":"hourly"}"#,
            "hourly at :00",
        ),
        (
            vec!["--daily", "09:00"],
            Rule::Daily { at: hm(9, 0) },
            r#"{"kind":"daily","at":"09:00"}"#,
            "daily at 09:00",
        ),
        (
            vec!["--weekly", "Mon", "08:15"],
            Rule::Weekly {
                weekday: Weekday::Mon,
                at: hm(8, 15),
            },
            r#"{"kind":"weekly","weekday":"monday","at":"08:15"}"#,
            "weekly on monday at 08:15",
        ),
        (
            vec!["--weekly", "SUNDAY", "23:59"],
            Rule::Weekly {
                weekday: Weekday::Sun,
                at: hm(23, 59),
            },
            r#"{"kind":"weekly","weekday":"sunday","at":"23:59"}"#,
            "weekly on sunday at 23:59",
        ),
        (
            vec!["--monthly", "1", "07:00"],
            Rule::Monthly {
                day: 1,
                at: hm(7, 0),
            },
            r#"{"kind":"monthly","day":1,"at":"07:00"}"#,
            "monthly on day 1 at 07:00",
        ),
        (
            vec!["--monthly", "31", "00:00"],
            Rule::Monthly {
                day: 31,
                at: hm(0, 0),
            },
            r#"{"kind":"monthly","day":31,"at":"00:00"}"#,
            "monthly on day 31 at 00:00",
        ),
    ];
    for (words, rule, json, cadence) in cases {
        let flags = scan(&argv(&words)).expect("scan");
        let parsed = rule_from(&flags).unwrap_or_else(|e| panic!("{words:?}: {e}"));
        assert_eq!(parsed, rule, "{words:?}");
        assert_eq!(serde_json::to_string(&parsed).expect("json"), json);
        assert_eq!(serde_json::from_str::<Rule>(json).expect("parse"), rule);
        assert_eq!(parsed.cadence(), cadence);
    }
    for (text, day) in [
        ("mon", Weekday::Mon),
        ("Tuesday", Weekday::Tue),
        ("WED", Weekday::Wed),
        ("thursday", Weekday::Thu),
        ("fri", Weekday::Fri),
        ("Sat", Weekday::Sat),
        ("sun", Weekday::Sun),
    ] {
        assert_eq!(parse_weekday(text).expect(text), day);
    }
}

#[test]
fn invalid_rules_are_refused() {
    let refused = |r: Result<(), PlanError>, what: &str| {
        assert!(
            matches!(r, Err(PlanError::InvalidRule(_))),
            "{what} must be refused as an invalid rule"
        );
    };
    for text in ["0m", "0h", "15", "15s", "m", "-5m", "1.5h", "9000h", ""] {
        refused(parse_every(text).map(drop), text);
    }
    for text in ["24:00", "09:60", "nine", "9", "09:00:00", ""] {
        refused(parse_clock(text).map(drop), text);
    }
    for text in ["0", "32", "-1", "x", ""] {
        refused(parse_month_day(text).map(drop), text);
    }
    for text in ["funday", "mo", ""] {
        refused(parse_weekday(text).map(drop), text);
    }
    for text in ["2031-02-30T09:00", "2031-01-15 09:30", "2031-01-15", ""] {
        refused(parse_once(text).map(drop), text);
    }
    assert_eq!(parse_month_day("31").expect("31"), 31);
    assert_eq!(parse_every("90m").expect("90m"), 5400);
    assert_eq!(parse_clock("9:05").expect("9:05"), hm(9, 5));
}

#[test]
fn an_unknown_zone_is_refused() {
    assert!(matches!(
        parse_zone("Mars/Base"),
        Err(PlanError::InvalidZone(z)) if z == "Mars/Base"
    ));
    assert!(matches!(parse_zone(""), Err(PlanError::InvalidZone(_))));
    assert_eq!(parse_zone("America/New_York").expect("ny"), NY);
    assert_eq!(parse_zone("UTC").expect("utc"), Tz::UTC);
}

#[test]
fn a_schedule_without_a_zone_is_refused() {
    assert!(matches!(resolve_zone(None, None), Err(PlanError::NoZone)));
    assert!(matches!(
        resolve_zone(None, Some("  ")),
        Err(PlanError::NoZone)
    ));
    assert_eq!(
        resolve_zone(None, Some("Europe/Paris")).expect("profile"),
        chrono_tz::Europe::Paris
    );
    assert_eq!(
        resolve_zone(Some("America/New_York"), Some("Europe/Paris")).expect("flag wins"),
        NY
    );
    assert!(matches!(
        resolve_zone(None, Some("Nowhere/Land")),
        Err(PlanError::InvalidZone(_))
    ));
    assert!(matches!(
        resolve_zone(Some("Nowhere/Land"), Some("Europe/Paris")),
        Err(PlanError::InvalidZone(_))
    ));
}

#[test]
fn a_gap_time_runs_at_the_end_of_the_gap() {
    // 2026-03-08: New York skips 02:00-03:00 EST -> EDT.
    assert_eq!(
        resolve_local(NY, local(2026, 3, 8, 2, 30)),
        Some(utc("2026-03-08T07:00:00Z")),
        "02:30 does not exist; the first valid instant is 03:00 EDT"
    );
    // 2026-11-01: 01:00-02:00 happens twice; the first is EDT (UTC-4).
    assert_eq!(
        resolve_local(NY, local(2026, 11, 1, 1, 30)),
        Some(utc("2026-11-01T05:30:00Z"))
    );
    assert_eq!(
        resolve_local(NY, local(2026, 7, 1, 9, 0)),
        Some(utc("2026-07-01T13:00:00Z"))
    );
    let once = schedule(
        Rule::Once {
            at: local(2026, 3, 8, 2, 30),
        },
        NY,
        utc("2026-01-01T00:00:00Z"),
    );
    assert_eq!(
        next_run(&once, utc("2026-01-01T00:00:00Z")),
        Some(utc("2026-03-08T07:00:00Z"))
    );
    assert_eq!(next_run(&once, utc("2026-03-08T07:00:00Z")), None);
}

#[test]
fn a_daily_plan_has_one_slot_per_local_day_across_dst() {
    for (from, first_day) in [
        // One minute before local midnight, so every time of day falls on the next day first.
        ("2026-03-06T04:59:00Z", (2026, 3, 6)),
        ("2026-10-30T03:59:00Z", (2026, 10, 30)),
    ] {
        for (h, m) in [(2, 30), (1, 30), (0, 0), (3, 0), (9, 0), (23, 59)] {
            let s = schedule(Rule::Daily { at: hm(h, m) }, NY, utc(from));
            let got = slots(&s, utc(from), 6);
            let days: Vec<_> = got
                .iter()
                .map(|t| t.with_timezone(&NY).date_naive())
                .collect();
            let start = chrono::NaiveDate::from_ymd_opt(first_day.0, first_day.1, first_day.2)
                .expect("day");
            let want: Vec<_> = (0..6).map(|i| start + Duration::days(i)).collect();
            assert_eq!(days, want, "daily {h:02}:{m:02} from {from}: {got:?}");
        }
    }
    let gap = schedule(
        Rule::Daily { at: hm(2, 30) },
        NY,
        utc("2026-03-07T12:00:00Z"),
    );
    assert_eq!(
        slots(&gap, utc("2026-03-07T12:00:00Z"), 2),
        vec![utc("2026-03-08T07:00:00Z"), utc("2026-03-09T06:30:00Z")]
    );
    let overlap = schedule(
        Rule::Daily { at: hm(1, 30) },
        NY,
        utc("2026-10-31T12:00:00Z"),
    );
    assert_eq!(
        slots(&overlap, utc("2026-10-31T12:00:00Z"), 2),
        vec![utc("2026-11-01T05:30:00Z"), utc("2026-11-02T06:30:00Z")],
        "the repeated 01:30 runs once, at its first occurrence"
    );
}

#[test]
fn monthly_day_31_clamps_to_the_last_day() {
    let s = schedule(
        Rule::Monthly {
            day: 31,
            at: hm(9, 0),
        },
        Tz::UTC,
        utc("2027-01-01T00:00:00Z"),
    );
    assert_eq!(
        slots(&s, utc("2027-01-01T00:00:00Z"), 4),
        vec![
            utc("2027-01-31T09:00:00Z"),
            utc("2027-02-28T09:00:00Z"),
            utc("2027-03-31T09:00:00Z"),
            utc("2027-04-30T09:00:00Z"),
        ]
    );
    let leap = schedule(
        Rule::Monthly {
            day: 30,
            at: hm(9, 0),
        },
        Tz::UTC,
        utc("2028-02-01T00:00:00Z"),
    );
    assert_eq!(
        next_run(&leap, utc("2028-02-01T00:00:00Z")),
        Some(utc("2028-02-29T09:00:00Z"))
    );
    let first = schedule(
        Rule::Monthly {
            day: 1,
            at: hm(7, 0),
        },
        NY,
        utc("2027-01-01T12:00:00Z"),
    );
    let got = slots(&first, utc("2027-01-01T12:00:00Z"), 4);
    let locals: Vec<_> = got.iter().map(|t| t.with_timezone(&NY)).collect();
    assert!(
        locals.iter().all(|t| t.day() == 1 && t.time() == hm(7, 0)),
        "{locals:?}"
    );
    assert_eq!(
        locals.iter().map(|t| t.month()).collect::<Vec<_>>(),
        vec![2, 3, 4, 5]
    );
}

#[test]
fn every_counts_from_the_anchor() {
    let anchor = utc("2027-01-01T10:07:00Z");
    let s = schedule(Rule::Every { secs: 900 }, NY, anchor);
    assert_eq!(next_run(&s, anchor), Some(utc("2027-01-01T10:22:00Z")));
    assert_eq!(
        next_run(&s, utc("2027-01-01T10:30:00Z")),
        Some(utc("2027-01-01T10:37:00Z"))
    );
    assert_eq!(
        next_run(&s, utc("2027-01-01T10:37:00Z")),
        Some(utc("2027-01-01T10:52:00Z"))
    );
}

#[test]
fn wall_clock_rules_pick_the_next_local_slot() {
    let kolkata: Tz = chrono_tz::Asia::Kolkata;
    let hourly = schedule(Rule::Hourly, kolkata, utc("2027-01-01T00:00:00Z"));
    // 10:20 UTC is 15:50 IST; the next local :00 is 16:00 IST = 10:30 UTC.
    assert_eq!(
        next_run(&hourly, utc("2027-01-01T10:20:00Z")),
        Some(utc("2027-01-01T10:30:00Z"))
    );
    // 2027-01-06 is a Wednesday; the next Monday 08:15 EST is 01-11 13:15 UTC.
    let weekly = schedule(
        Rule::Weekly {
            weekday: Weekday::Mon,
            at: hm(8, 15),
        },
        NY,
        utc("2027-01-06T12:00:00Z"),
    );
    assert_eq!(
        slots(&weekly, utc("2027-01-06T12:00:00Z"), 2),
        vec![utc("2027-01-11T13:15:00Z"), utc("2027-01-18T13:15:00Z")]
    );
}

/// #14325: one clock time in UTC and in London across London's clock change
/// (2027-03-28): UTC never moves, London does. Test: this test.
#[test]
fn a_weekly_time_keeps_its_named_zone_across_a_clock_change() {
    let from = utc("2027-03-25T00:00:00Z");
    for (zone, second) in [
        ("UTC", "2027-04-02T16:00:00Z"),
        ("Europe/London", "2027-04-02T15:00:00Z"),
    ] {
        let rule = Rule::Weekly {
            weekday: Weekday::Fri,
            at: hm(16, 0),
        };
        let weekly = schedule(rule, parse_zone(zone).expect("zone"), from);
        assert_eq!(
            slots(&weekly, from, 2),
            vec![utc("2027-03-26T16:00:00Z"), utc(second)],
            "{zone}"
        );
    }
}
