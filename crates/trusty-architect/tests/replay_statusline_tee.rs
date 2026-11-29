//! #12030 P3a: the `statusline-tee.sh` recordings replay clean against the
//! shipped `trusty-architect-statusline-tee`.
//!
//! Recorded from the frozen script (architect `2088d57a4b`) under the
//! sandbox's `/bin/bash`. tm is `/bin/sh` reading the sandbox's
//! `statusline` stand-in, which copies its stdin to `stdin-seen-by-tm`, so
//! the written-file channel holds the exact bytes tm received. The binary
//! needs no clock, so it is the replay target itself.
//! Divergences (Architect ruling Q4, and the signal case): where tm cannot
//! start (126, 127) or dies by a signal, bash's stderr names the script, a
//! line number or job pids; those recordings compare every channel but
//! stderr, and [`STDERR_DIVERGES`] lists them.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use trusty_architect::replay::{Channel, Recording, Target, load, replay};

const DIR: &str = "tests/fixtures/replay/statusline-tee";

/// Recordings whose stderr is bash's own text, with its exit code.
const STDERR_DIVERGES: [(&str, i32); 6] = [
    ("default-tm-empty-env.json", 127),
    ("default-tm-missing.json", 127),
    ("default-tm-not-executable.json", 126),
    ("tm-missing.json", 127),
    ("tm-not-executable.json", 126),
    ("tm-signal.json", 143),
];

fn fixtures() -> Vec<(String, Recording)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(DIR);
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            let rec = load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            out.push((name, rec));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn diverges(name: &str) -> bool {
    STDERR_DIVERGES.iter().any(|(n, _)| *n == name)
}

#[test]
fn statusline_tee_recordings_replay_clean_against_the_port() {
    let target = Target {
        program: env!("CARGO_BIN_EXE_trusty-architect-statusline-tee").into(),
        prefix: Vec::new(),
    };
    let parent = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let recs = fixtures();
    let mut failed = Vec::new();
    for (name, rec) in &recs {
        let found = replay(rec, &target, &parent, Duration::from_secs(60)).unwrap();
        let kept: Vec<_> = found
            .into_iter()
            .filter(|m| !(diverges(name) && m.channel == Channel::Stderr))
            .collect();
        if !kept.is_empty() {
            failed.push(format!("{name}: {kept:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    assert_eq!(recs.len(), 26, "{} recordings", recs.len());
}

/// The ruled stderr exceptions are exactly the start failures and the
/// signal: each has bash's text on stderr and the listed exit code, and no
/// other recording may skip its stderr.
#[test]
fn statusline_tee_stderr_divergences_are_only_the_ruled_cases() {
    let recs = fixtures();
    for (name, code) in STDERR_DIVERGES {
        let (_, rec) = recs.iter().find(|(n, _)| n == name).expect(name);
        assert_eq!(rec.exit, code, "{name}");
        assert!(
            rec.stderr.contains("{PROG}/statusline-tee.sh: line 30:"),
            "{name}"
        );
    }
    for (name, rec) in &recs {
        if [126, 127].contains(&rec.exit) || rec.exit > 128 {
            assert!(
                diverges(name),
                "{name} exits {} but compares stderr",
                rec.exit
            );
        }
    }
}

/// AC1 coverage: with and without `"rate_limits"`, trailing newlines, empty
/// stdin, extra args, a failing tm, a passed-through code, a missing inbox;
/// and no cache write without `"rate_limits"`.
#[test]
fn statusline_tee_recordings_cover_the_acceptance_cases() {
    let recs = fixtures();
    let get = |n: &str| &recs.iter().find(|(r, _)| r == n).expect(n).1;
    const CACHE: &str = "inbox/statusline-usage.json";
    assert!(get("rate-limits.json").writes.contains_key(CACHE));
    for n in [
        "no-rate-limits.json",
        "rate-limits-unquoted.json",
        "empty-stdin.json",
    ] {
        assert!(!get(n).writes.contains_key(CACHE), "{n} wrote the cache");
        assert!(
            get(n).files.contains_key(CACHE),
            "{n} has a cache to leave alone"
        );
    }
    assert!(get("trailing-newlines.json").stdin.ends_with("\n\n\n"));
    assert_eq!(get("empty-stdin.json").stdin, "");
    assert!(get("extra-args.json").argv.iter().any(String::is_empty));
    assert_eq!(get("tm-fails.json").exit, 1);
    assert_eq!(get("tm-exit-42.json").exit, 42);
    let missing = get("missing-inbox.json");
    assert_eq!(missing.exit, 0);
    assert!(missing.writes.keys().all(|k| k == "stdin-seen-by-tm"));
    for (name, rec) in &recs {
        // The 126 and 127 recordings write the cache but run no tm.
        if let (Some(Some(cache)), Some(Some(seen))) =
            (rec.writes.get(CACHE), rec.writes.get("stdin-seen-by-tm"))
        {
            let body = cache.split_once('\n').map_or("", |(_, b)| b);
            assert_eq!(
                body,
                format!("{seen}\n"),
                "{name}: the cache holds tm's payload"
            );
        }
    }
}
