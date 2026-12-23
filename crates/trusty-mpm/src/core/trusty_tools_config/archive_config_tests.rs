//! Coverage for the `archive:` config section (#12739).

use std::path::Path;

use super::*;

fn section(bucket: Option<&str>, profile: Option<&str>) -> ArchiveConfig {
    ArchiveConfig {
        bucket: bucket.map(str::to_string),
        aws_profile: profile.map(str::to_string),
        ..ArchiveConfig::default()
    }
}

#[test]
fn missing_bucket_is_refused() {
    let dir = Path::new("/logs");
    assert_eq!(
        resolve_archive(None, dir, None),
        Err(ArchiveConfigError::MissingBucket)
    );
    assert_eq!(
        resolve_archive(Some(&section(Some("  "), Some("p"))), dir, None),
        Err(ArchiveConfigError::MissingBucket)
    );
}

#[test]
fn missing_profile_is_refused() {
    assert_eq!(
        resolve_archive(Some(&section(Some("b"), None)), Path::new("/logs"), None),
        Err(ArchiveConfigError::MissingProfile)
    );
}

#[test]
fn defaults_fill_the_ledger_and_age() {
    let r = resolve_archive(
        Some(&section(Some("bkt"), Some("arch"))),
        Path::new("/data/logs"),
        None,
    )
    .expect("resolves");
    assert_eq!(r.ledger_path, Path::new("/data/logs/.archive-ledger.jsonl"));
    assert_eq!(r.min_age_days, DEFAULT_MIN_AGE_DAYS);
    assert_eq!(r.prefix, "");
    assert_eq!(
        r.destination,
        DestinationUri::parse("s3://bkt?profile=arch").expect("uri")
    );

    let mut with_prefix = section(Some("bkt"), Some("arch"));
    with_prefix.prefix = Some("/team/".to_string());
    // The default path, spelled with `~`, is accepted.
    with_prefix.ledger_path = Some("~/logs/.archive-ledger.jsonl".into());
    with_prefix.min_age_days = Some(3);
    let r = resolve_archive(
        Some(&with_prefix),
        Path::new("/home/example/logs"),
        Some(Path::new("/home/example")),
    )
    .expect("resolves");
    assert_eq!(r.prefix, "team");
    assert_eq!(
        r.ledger_path,
        Path::new("/home/example/logs/.archive-ledger.jsonl")
    );
    assert_eq!(r.min_age_days, 3);
    assert_eq!(r.destination.prefix(), "team");
}

/// #12739 (critic LOW): trusty-memory reads the ledger only at its default
/// place, so any other `archive.ledger_path` is refused.
#[test]
fn non_default_ledger_path_is_refused() {
    let mut s = section(Some("bkt"), Some("arch"));
    s.ledger_path = Some("~/ledger.jsonl".into());
    let err = resolve_archive(Some(&s), Path::new("/x"), Some(Path::new("/home/example")))
        .expect_err("a non-default ledger is refused");
    assert_eq!(
        err,
        ArchiveConfigError::LedgerPathNotDefault {
            configured: "/home/example/ledger.jsonl".into(),
            expected: "/x/.archive-ledger.jsonl".into(),
        }
    );
}

#[test]
fn uri_hostile_values_are_refused() {
    let r = resolve_archive(
        Some(&section(Some("b?x=1"), Some("p"))),
        Path::new("/l"),
        None,
    );
    assert!(matches!(
        r,
        Err(ArchiveConfigError::BadValue {
            field: "bucket",
            ..
        })
    ));
    let r = resolve_archive(
        Some(&section(Some("b"), Some("p&region=x"))),
        Path::new("/l"),
        None,
    );
    assert!(matches!(
        r,
        Err(ArchiveConfigError::BadValue {
            field: "aws_profile",
            ..
        })
    ));
    let mut zero = section(Some("b"), Some("p"));
    zero.min_age_days = Some(0);
    assert_eq!(
        resolve_archive(Some(&zero), Path::new("/l"), None),
        Err(ArchiveConfigError::ZeroMinAge)
    );
}

#[test]
fn archive_section_round_trips() {
    let yaml = "archive:\n  bucket: b\n  aws_profile: p\n  min_age_days: 2\n";
    let cfg: super::super::TrustyToolsConfig = serde_yaml::from_str(yaml).expect("parses");
    let archive = cfg.archive.expect("section present");
    assert_eq!(archive.bucket.as_deref(), Some("b"));
    assert_eq!(archive.min_age_days, Some(2));
    let back = serde_yaml::to_string(&archive).expect("serialises");
    assert!(back.contains("aws_profile: p"), "{back}");
}
