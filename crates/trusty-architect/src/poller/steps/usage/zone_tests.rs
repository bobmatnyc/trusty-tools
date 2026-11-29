//! Unit tests for `zone.rs`. Expected values were printed by CPython 3.14
//! `zoneinfo` on synthetic times (system zone data 2026f).

use super::*;

type R = Result<(), UsageError>;

fn at(s: &str) -> Result<UtcTime, UsageError> {
    UtcTime::parse_iso(s)
}

fn wall(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> Wall {
    Wall {
        year,
        month,
        day,
        hour,
        minute,
        second: 0,
        micro: 0,
    }
}

fn resolve(zone: &str, w: Wall) -> Result<String, UsageError> {
    Ok(Zone::parse(zone)?.resolve(w)?.iso())
}

/// Fail-Open: no bad or unknown key reads as UTC.
#[test]
fn zone_parse_refuses_bad_and_unknown_keys() -> R {
    assert_eq!(Zone::parse("America/New_York")?, Zone::NEW_YORK);
    assert_eq!(Zone::parse("Asia/Kolkata")?.name(), "Asia/Kolkata");
    for bad in [
        "",
        "/etc/localtime",
        "../etc/passwd",
        "America//New_York",
        "America/",
    ] {
        assert!(
            matches!(Zone::parse(bad), Err(UsageError::BadZoneKey(ref k)) if k == bad),
            "{bad:?}"
        );
    }
    // zoneinfo raises ZoneInfoNotFoundError for each; a trailing space included.
    for unknown in ["Mars/Olympus", "America/New_York ", "Not_A/Zone"] {
        let err = Zone::parse(unknown).map(Zone::name);
        assert!(
            matches!(err, Err(UsageError::UnknownZone(ref k)) if k == unknown),
            "{unknown:?} gave {err:?}"
        );
    }
    assert_eq!(
        UsageError::UnknownZone("Mars/Olympus".into()).to_string(),
        "ZoneInfoNotFoundError: 'No time zone found with key Mars/Olympus'"
    );
    Ok(())
}

#[test]
fn zone_resolve_matches_zoneinfo_fold_zero() -> R {
    let ny = "America/New_York";
    // Spring-forward gap: the offset before the gap (EST).
    assert_eq!(
        resolve(ny, wall(2027, 3, 14, 2, 30))?,
        "2027-03-14T07:30:00Z"
    );
    // Fall-back overlap: the earlier instant (EDT).
    assert_eq!(
        resolve(ny, wall(2026, 11, 1, 1, 30))?,
        "2026-11-01T05:30:00Z"
    );
    assert_eq!(
        resolve(ny, wall(2200, 1, 15, 12, 0))?,
        "2200-01-15T17:00:00Z"
    );
    assert_eq!(
        resolve("Asia/Kolkata", wall(2026, 10, 4, 2, 15))?,
        "2026-10-03T20:45:00Z"
    );
    assert_eq!(
        resolve("Europe/London", wall(2026, 4, 5, 1, 45))?,
        "2026-04-05T00:45:00Z"
    );
    // A 30-minute gap and a 30-minute overlap.
    let lh = "Australia/Lord_Howe";
    assert_eq!(
        resolve(lh, wall(2026, 10, 4, 2, 15))?,
        "2026-10-03T15:45:00Z"
    );
    assert_eq!(
        resolve(lh, wall(2026, 4, 5, 1, 45))?,
        "2026-04-04T14:45:00Z"
    );
    let mut w = wall(2026, 7, 1, 12, 0);
    w.micro = 250_000;
    assert_eq!(Zone::NEW_YORK.resolve(w)?.micros() % US_PER_S, 250_000);
    for bad in [
        wall(2026, 2, 30, 0, 0),
        wall(0, 1, 1, 0, 0),
        wall(2026, 13, 1, 0, 0),
        wall(2026, 1, 1, 24, 0),
    ] {
        assert!(
            matches!(Zone::NEW_YORK.resolve(bad), Err(UsageError::BadDate(_))),
            "{bad:?}"
        );
    }
    Ok(())
}

#[test]
fn zone_wall_matches_astimezone() -> R {
    let w = Zone::NEW_YORK.wall(at("1969-07-20T20:17:40.123456Z")?)?;
    let want = Wall {
        year: 1969,
        month: 7,
        day: 20,
        hour: 16,
        minute: 17,
        second: 40,
        micro: 123_456,
    };
    assert_eq!(w, want);
    assert_eq!(
        Zone::NEW_YORK.offset_secs(at("1969-07-20T20:17:40Z")?),
        -4 * 3600
    );
    // Before 2007 the US rule differed: zoneinfo reads EST on both days.
    assert_eq!(at("2005-03-20T12:00:00Z")?.ny(), "Sun 03-20 07:00");
    assert_eq!(at("2005-11-03T12:00:00Z")?.ny(), "Thu 11-03 07:00");
    assert_eq!(at("9999-12-31T23:59:59Z")?.ny(), "Fri 12-31 18:59");
    // astimezone raises OverflowError when the local date falls before year 1.
    let first = at("0001-01-01T03:00:00Z")?;
    assert!(matches!(
        Zone::NEW_YORK.wall(first),
        Err(UsageError::OutOfRange)
    ));
    Ok(())
}

/// Divergence (a): the zone data is IANA 2024a, bundled in chrono-tz 0.9.0.
/// zoneinfo on a host with 2025b or later accepts `America/Coyhaique`, and on
/// a case-insensitive file system accepts any key casing. Later rule changes
/// are absent: zoneinfo with 2026f data reads -03:00 for Asuncion in July 2025
/// and -07:00 for Vancouver in December 2026. New York agrees from 2024 to 2099.
#[test]
fn zone_data_is_2024a() -> R {
    for key in ["America/Coyhaique", "america/new_york"] {
        assert!(
            matches!(Zone::parse(key), Err(UsageError::UnknownZone(_))),
            "{key}"
        );
    }
    let offset = |zone: &str, s: &str| -> Result<i64, UsageError> {
        Ok(Zone::parse(zone)?.offset_secs(at(s)?))
    };
    assert_eq!(
        offset("America/Asuncion", "2025-07-01T12:00:00Z")?,
        -4 * 3600
    );
    assert_eq!(
        offset("America/Vancouver", "2026-12-15T12:00:00Z")?,
        -8 * 3600
    );
    assert_eq!(
        offset("America/New_York", "2026-12-15T12:00:00Z")?,
        -5 * 3600
    );
    Ok(())
}

/// Divergence (b): chrono-tz holds transitions for years before 2100, so
/// from 2100 a zone keeps its last offset (EST for New York). zoneinfo
/// extends the POSIX rule: 2100-07-01T16:00Z prints `Thu 07-01 12:00`
/// there, and 12:00 that day resolves to 16:00Z.
#[test]
fn zone_rules_stop_after_2099() -> R {
    assert_eq!(at("2099-07-01T16:00:00Z")?.ny(), "Wed 07-01 12:00");
    assert_eq!(at("2100-07-01T16:00:00Z")?.ny(), "Thu 07-01 11:00");
    assert_eq!(
        resolve("America/New_York", wall(2099, 7, 1, 12, 0))?,
        "2099-07-01T16:00:00Z"
    );
    assert_eq!(
        resolve("America/New_York", wall(2100, 7, 1, 12, 0))?,
        "2100-07-01T17:00:00Z"
    );
    Ok(())
}

/// #12030 P3c2: `astimezone` sets `fold`, `replace` keeps it, and zoneinfo
/// reads `fold=1` as the later instant (overlap) or the later offset (gap).
#[test]
fn zone_fold_matches_zoneinfo() -> R {
    let ny = Zone::NEW_YORK;
    // 2026-11-01 01:30 New York: 05:30Z is the first pass, 06:30Z the second.
    assert_eq!(ny.wall_fold(at("2026-11-01T05:30:00Z")?)?.1, false);
    assert_eq!(ny.wall_fold(at("2026-11-01T06:30:00Z")?)?.1, true);
    assert_eq!(ny.wall_fold(at("2026-10-07T16:12:00Z")?)?.1, false);
    let overlap = wall(2026, 11, 1, 1, 30);
    assert_eq!(
        ny.resolve_fold(overlap, false)?.iso(),
        "2026-11-01T05:30:00Z"
    );
    assert_eq!(
        ny.resolve_fold(overlap, true)?.iso(),
        "2026-11-01T06:30:00Z"
    );
    let gap = wall(2026, 3, 8, 2, 30);
    assert_eq!(ny.resolve_fold(gap, false)?.iso(), "2026-03-08T07:30:00Z");
    assert_eq!(ny.resolve_fold(gap, true)?.iso(), "2026-03-08T06:30:00Z");
    // fold is ignored off a transition.
    let plain = wall(2026, 10, 7, 12, 0);
    assert_eq!(ny.resolve_fold(plain, true)?, ny.resolve(plain)?);
    // timedelta(days=1) and datetime()'s range.
    assert_eq!(wall(2026, 12, 31, 3, 0).next_day()?, wall(2027, 1, 1, 3, 0));
    assert_eq!(wall(2028, 2, 28, 3, 0).next_day()?, wall(2028, 2, 29, 3, 0));
    assert!(matches!(
        wall(9999, 12, 31, 3, 0).next_day(),
        Err(UsageError::OutOfRange)
    ));
    assert!(wall(2026, 10, 7, 12, 0).naive_micros()? < wall(2026, 10, 7, 12, 1).naive_micros()?);
    assert!(matches!(
        wall(2026, 10, 7, 12, 99).naive_micros(),
        Err(UsageError::BadDate(_))
    ));
    Ok(())
}
