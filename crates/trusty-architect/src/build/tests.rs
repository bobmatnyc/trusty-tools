//! Unit tests of the build port's text rules, runner rule and gh directories.
//! Expected values printed by Python 3.14 from `build_pipeline.py` and
//! `build_waits.py` (`re_cases.py` in tests/fixtures/build/README.md).
// #12284: the W2d build port.

use super::cancel::{GhDirs, gh_env, id_ok, repo_ok};
use super::stages::runner_where;
use super::text::{classify, deploy_wf, has_pin, names_pr, pr_numbers, release_wf, verdict};
use super::{BuildRig, iso_epoch, st, ts_of};
use crate::pyjson_load::loads;

#[test]
fn text_rules_match_python_re() {
    for (t, want) in [
        ("Release binaries", true),
        ("dist", true),
        ("distro", false),
        ("PACKAGE", true),
        ("ci", false),
    ] {
        assert_eq!(release_wf(t), want, "release {t}");
    }
    for (t, want) in [("Deploy", true), ("Installer", true), ("nope", false)] {
        assert_eq!(deploy_wf(t), want, "deploy {t}");
    }
    for (t, want) in [
        ("pinned #3", true),
        ("Pin", true),
        ("spin", false),
        ("pins", false),
        ("pinnedx", false),
        ("x-pin.", true),
    ] {
        assert_eq!(has_pin(t), want, "pin {t}");
    }
    for (t, want) in [
        ("critic APPROVED #4", Some("APPROVED")),
        ("BLOCKED", Some("BLOCKED")),
        ("APPROVEX APPROVES", Some("APPROVES")),
        ("xCHANGES", None),
        ("CHANGES_", None),
        ("approve", None),
    ] {
        assert_eq!(verdict(t).as_deref(), want, "verdict {t}");
    }
    assert_eq!(pr_numbers("#12 #1234567 #7a #8, #\u{663}"), vec![12, 8, 3]);
    assert_eq!(pr_numbers("##5"), vec![5]);
    assert_eq!(pr_numbers("#0"), vec![0]);
    for (t, bare, want) in [
        ("org/Repo#12 x", false, true),
        ("ORG/repo/pull/12", false, true),
        ("org/repo#123", false, false),
        ("see #12", true, true),
        ("see #12", false, false),
        ("a/#12", true, false),
        ("x#12", true, false),
        ("#12_", true, false),
    ] {
        assert_eq!(
            names_pr(t, "org/repo", 12, bare),
            want,
            "names_pr {t} {bare}"
        );
    }
    for (t, want) in [
        ("CI red", "ci"),
        ("the check", "ci"),
        ("critic", "review"),
        ("pinning", "pin"),
        ("spin", "other"),
        ("nothing", "other"),
        ("circle", "other"),
    ] {
        assert_eq!(classify(t), want, "classify {t}");
    }
}

#[test]
fn runner_where_rules() {
    let rig = BuildRig {
        owner_label: "Owner".into(),
        runner_host: "GATE".into(),
        runner_match: "evo".into(),
    };
    for (job, want) in [
        ("{}", "not assigned yet"),
        (r#"{"runner_name": "evo-3"}"#, "GATE evo-3"),
        (r#"{"labels": ["Evo"]}"#, "GATE"),
        (
            r#"{"runner_name": "r1", "labels": ["self-hosted", "macOS"]}"#,
            "Mac r1",
        ),
        (
            r#"{"runner_name": "mac-mini", "labels": ["self-hosted"]}"#,
            "Mac mac-mini",
        ),
        (
            r#"{"runner_name": "b", "labels": ["self-hosted", "linux"]}"#,
            "self-hosted b",
        ),
        (r#"{"labels": ["ubuntu-latest"]}"#, "GitHub ubuntu-latest"),
        (
            r#"{"runner_name": "GitHub Actions 5", "labels": ["self-hosted"]}"#,
            "self-hosted GitHub Actions 5",
        ),
        (r#"{"runner_name": "x"}"#, "GitHub x"),
    ] {
        let v = loads(job).expect("fixture json");
        assert_eq!(runner_where(&v, &rig), want, "{job}");
    }
}

#[test]
fn times_parse_as_python_strptime() {
    assert_eq!(ts_of(&st("2026-11-16T06:00:00Z")), Some(1_794_808_800.0));
    assert_eq!(ts_of(&st("0001-01-01T00:00:00Z")), None);
    assert_eq!(ts_of(&st("")), None);
    assert_eq!(iso_epoch(&st("2026-11-20T01:20Z")), Some(1_795_137_600.0));
    assert_eq!(
        iso_epoch(&st("2026-11-20T01:20:05Z")),
        Some(1_795_137_605.0)
    );
    assert_eq!(iso_epoch(&st("nope")), None);
}

#[test]
fn gh_dirs_pick_the_owner_dir() {
    let dirs = GhDirs {
        default: "/cfg/a".into(),
        by_owner: vec![("OrgB".into(), "/cfg/b".into())],
    };
    assert_eq!(dirs.for_repo("orgb/x"), "/cfg/b");
    assert_eq!(dirs.for_repo("other/x"), "/cfg/a");
    assert!(
        repo_ok("a/b")
            && repo_ok("a.b/c-d\n")
            && !repo_ok("-a/b")
            && !repo_ok("a/")
            && !repo_ok("a/b/c")
    );
    assert!(id_ok("123") && id_ok("1\n") && !id_ok("") && !id_ok("1a") && !id_ok(&"9".repeat(21)));
}

// #12284: the cancel child never inherits a token and acts as the owner's login.
#[test]
fn gh_env_drops_the_tokens_and_sets_the_owner_config_dir() {
    let dirs = GhDirs {
        default: "/cfg/a".into(),
        by_owner: vec![("OrgB".into(), "/cfg/b".into())],
    };
    let input = [
        ("PATH", "/usr/bin"),
        ("GH_TOKEN", "t1"),
        ("GITHUB_TOKEN", "t2"),
        ("GH_CONFIG_DIR", "/cfg/old"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()));
    let env = gh_env("orgb/x", &dirs, input);
    assert_eq!(
        env,
        [
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("GH_CONFIG_DIR".to_owned(), "/cfg/b".to_owned()),
        ]
    );
}
