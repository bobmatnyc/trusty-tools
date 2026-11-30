//! Tests for the PR watch's REST reads (#11233).

use std::cell::RefCell;

use super::*;
use crate::core::gh_rate_limit::classify_any;
use crate::core::pr_watch::pace::{BACKOFF_MAX_SECS, Pace, wait_secs};
use crate::core::pr_watch::verdict::{Verdict, judge};

const PULL_OPEN: &str = r#"{"state":"open","merged":false,"merged_at":null,"head":{"sha":"abc"},"base":{"ref":"main"}}"#;

/// `gh api --include` stdout for `status` with `etag` and `body`.
fn included(status: &str, etag: &str, body: &str) -> String {
    format!("HTTP/2.0 {status}\nContent-Type: application/json\nEtag: {etag}\n\n{body}")
}

fn raw(success: bool, stdout: String, stderr: &str) -> RawOut {
    RawOut {
        success,
        status: if success {
            "exit status: 0"
        } else {
            "exit status: 1"
        }
        .into(),
        stdout,
        stderr: stderr.into(),
    }
}

#[test]
fn parse_included_reads_status_etag_and_body() {
    let r = parse_included(&included("200 OK", "\"e1\"", "{\"a\":1}")).expect("parses");
    assert_eq!(r.status, 200);
    assert_eq!(r.etag.as_deref(), Some("\"e1\""));
    assert_eq!(r.body, "{\"a\":1}");
    // gh's real 304: headers, a blank line, no body; CRLF tolerated.
    let r = parse_included("HTTP/2.0 304 Not Modified\r\nEtag: \"e1\"\r\n\r\n").expect("304");
    assert_eq!((r.status, r.body.as_str()), (304, ""));
    assert!(
        parse_included("{\"state\":\"open\"}").is_err(),
        "no status line"
    );
    assert!(parse_included("").is_err());
}

/// 🔴 #11233: the second read sends the cached ETag; the 304 answers the
/// cached body as not modified, never as an empty or closed PR.
#[test]
fn a_second_read_sends_the_etag_and_a_304_answers_the_cached_body() {
    let cache = EtagCache::default();
    let path = "repos/o/r/pulls/7";
    let seen: RefCell<Vec<Vec<String>>> = RefCell::default();
    let run = |stdout: String, success: bool| {
        let seen = &seen;
        move |args: &[&str]| {
            seen.borrow_mut()
                .push(args.iter().map(|a| (*a).to_string()).collect());
            Ok::<_, anyhow::Error>(raw(
                success,
                stdout,
                if success { "" } else { "gh: HTTP 304" },
            ))
        }
    };
    let first = conditional_get(
        &cache,
        path,
        run(included("200 OK", "\"e1\"", PULL_OPEN), true),
    )
    .expect("200");
    assert_eq!(first, Fetched::Fresh(PULL_OPEN.into()));
    // gh exits 1 on a 304; the status line decides, not the exit.
    let second = conditional_get(
        &cache,
        path,
        run(included("304 Not Modified", "\"e1\"", ""), false),
    )
    .expect("a 304 is not an error");
    assert_eq!(second, Fetched::NotModified(PULL_OPEN.into()));
    let seen = seen.borrow();
    assert_eq!(seen[0], ["api", "--include", path]);
    assert_eq!(
        seen[1],
        ["api", "--include", "-H", "If-None-Match: \"e1\"", path]
    );
    let (state, head, _) = parse_rest_pull(second.body()).expect("cached body parses");
    assert_eq!((state.as_str(), head.as_str()), ("OPEN", "abc"));
}

#[test]
fn a_304_with_nothing_cached_is_an_error() {
    let cache = EtagCache::default();
    let err = conditional_get(&cache, "repos/o/r/pulls/7", |_| {
        Ok(raw(
            false,
            included("304 Not Modified", "\"e1\"", ""),
            "gh: HTTP 304",
        ))
    })
    .expect_err("a 304 with no body to reuse must not read as a PR");
    assert!(
        format!("{err:#}").contains("304 with no cached body"),
        "{err:#}"
    );
}

/// 🔴 #11233 fail-open guard: a rate-limited REST reply is an error the loop
/// classifies as a limit, and it leaves the cached ETag and body untouched.
#[test]
fn a_rate_limited_reply_is_an_error_the_loop_classifies() {
    let cache = EtagCache::default();
    cache.put("p", "\"e1\"".into(), PULL_OPEN.into());
    let body = r#"{"message":"API rate limit exceeded for user ID 1."}"#;
    let err = conditional_get(&cache, "p", |_| {
        Ok(raw(
            false,
            included("403 Forbidden", "\"x\"", body),
            "gh: API rate limit exceeded for user ID 1. (HTTP 403)",
        ))
    })
    .expect_err("a 403 is an error");
    assert!(classify_any(&err).is_some(), "{err:#}");
    assert_eq!(
        cache.get("p"),
        Some(("\"e1\"".to_string(), PULL_OPEN.to_string()))
    );
    // A 5xx, and a reply with no status line at all, are errors too.
    let five = conditional_get(&cache, "p", |_| {
        Ok(raw(
            false,
            included("502 Bad Gateway", "\"x\"", "oops"),
            "gh: HTTP 502",
        ))
    });
    assert!(five.is_err());
    let none = conditional_get(&cache, "p", |_| {
        Ok(raw(
            false,
            String::new(),
            "error connecting to api.github.com",
        ))
    });
    assert!(format!("{:#}", none.expect_err("no reply")).contains("error connecting"));
}

#[test]
fn parse_rest_pull_maps_state_head_and_base() {
    let s = |state: &str, merged: bool| {
        format!(
            r#"{{"state":"{state}","merged":{merged},"head":{{"sha":"h"}},"base":{{"ref":"b"}}}}"#
        )
    };
    let st = |body: String| parse_rest_pull(&body).expect("parses").0;
    assert_eq!(st(s("open", false)), "OPEN");
    assert_eq!(st(s("closed", false)), "CLOSED");
    assert_eq!(st(s("closed", true)), "MERGED");
    let at = r#"{"state":"closed","merged_at":"2026-11-29T00:00:00Z","head":{"sha":"h"},"base":{"ref":"b"}}"#;
    assert_eq!(parse_rest_pull(at).expect("parses").0, "MERGED");
}

/// 🔴 #11233 fail-closed: nothing but a real pull body reads as a state.
#[test]
fn an_unparsable_pull_is_an_error_never_closed() {
    for bad in [
        "",
        "not json",
        "{}",
        r#"{"message":"Not Found"}"#,
        r#"{"state":"weird","head":{"sha":"h"},"base":{"ref":"b"}}"#,
        r#"{"state":"open","base":{"ref":"b"}}"#,
    ] {
        assert!(parse_rest_pull(bad).is_err(), "{bad:?} must not parse");
    }
}

#[test]
fn check_runs_and_statuses_become_rollup_entries() {
    let (runs, total) = parse_check_runs(
        r#"{"total_count":2,"check_runs":[
            {"name":"ci","status":"completed","conclusion":"success","completed_at":"2026-11-29T00:00:00Z"},
            {"name":"lint","status":"in_progress","conclusion":null}]}"#,
    )
    .expect("parses");
    assert_eq!((runs.len(), total), (2, 2));
    assert_eq!(judge(&runs, &["ci".to_string()]), Verdict::Green);
    assert_eq!(judge(&runs, &["lint".to_string()]), Verdict::Pending);
    let (statuses, _) = parse_statuses(
        r#"{"state":"failure","total_count":1,"statuses":[{"context":"deploy","state":"failure"}]}"#,
    )
    .expect("parses");
    assert_eq!(judge(&statuses, &["deploy".to_string()]), Verdict::Red);
    assert!(parse_check_runs(r#"{"message":"Not Found"}"#).is_err());
    assert!(parse_statuses("{}").is_err());
}

/// A getter over canned bodies that records every path it is asked for.
struct Canned {
    paths: Vec<String>,
    fresh: bool,
    pull: String,
}

impl Canned {
    fn new(pull: &str, fresh: bool) -> Self {
        Self {
            paths: Vec::new(),
            fresh,
            pull: pull.into(),
        }
    }

    fn get(&mut self, path: &str) -> anyhow::Result<Fetched> {
        self.paths.push(path.to_string());
        let body = if path.contains("/pulls/") {
            self.pull.clone()
        } else if path.contains("/check-runs") {
            r#"{"total_count":1,"check_runs":[{"name":"ci","status":"completed","conclusion":"failure"}]}"#.into()
        } else if path.contains("/status") {
            r#"{"total_count":0,"statuses":[]}"#.into()
        } else {
            anyhow::bail!("unexpected path {path}")
        };
        Ok(if self.fresh {
            Fetched::Fresh(body)
        } else {
            Fetched::NotModified(body)
        })
    }
}

/// 🔴 #11233: the snapshot comes from REST paths only — no `graphql`.
#[test]
fn rest_view_reads_only_rest_paths() {
    let mut c = Canned::new(PULL_OPEN, true);
    let snap = rest_view("o/r", 7, &mut |p: &str| c.get(p)).expect("reads");
    assert_eq!(
        (snap.state.as_str(), snap.head.as_str(), snap.base.as_str()),
        ("OPEN", "abc", "main")
    );
    assert_eq!(judge(&snap.rollup, &["ci".to_string()]), Verdict::Red);
    assert!(snap.fresh);
    assert_eq!(
        c.paths,
        [
            "repos/o/r/pulls/7",
            "repos/o/r/commits/abc/check-runs?per_page=100&page=1",
            "repos/o/r/commits/abc/status?per_page=100&page=1",
        ]
    );
    assert!(c.paths.iter().all(|p| !p.contains("graphql")));
}

#[test]
fn rest_view_of_a_merged_pr_skips_the_checks() {
    let merged = r#"{"state":"closed","merged":true,"head":{"sha":"abc"},"base":{"ref":"main"}}"#;
    let mut c = Canned::new(merged, true);
    let snap = rest_view("o/r", 7, &mut |p: &str| c.get(p)).expect("reads");
    assert!(snap.is_done());
    assert_eq!(c.paths, ["repos/o/r/pulls/7"]);
}

#[test]
fn a_pr_unchanged_on_every_path_is_not_fresh() {
    let mut c = Canned::new(PULL_OPEN, false);
    let snap = rest_view("o/r", 7, &mut |p: &str| c.get(p)).expect("reads");
    assert!(!snap.fresh, "every read was a 304");
    assert_eq!(
        snap.state, "OPEN",
        "a 304 is the cached PR, not a closed one"
    );
    assert_eq!(snap.rollup.len(), 1);
}

// `wait_secs(60, 0)` is the every-tick base. The loop's first back-off poll
// has `unchanged == 1`, so its real waits are the n = 1.. values: 120, 240, 240.
#[test]
fn pace_waits_double_to_the_cap() {
    assert_eq!(
        (0..5).map(|n| wait_secs(60, n)).collect::<Vec<_>>(),
        [60, 120, 240, 240, 240]
    );
    assert_eq!(wait_secs(60, 40), BACKOFF_MAX_SECS, "no overflow");
    assert_eq!(wait_secs(600, 3), 600, "an override above the cap is kept");
    let mut p = Pace::default();
    assert!(p.due(0, 60));
    p.after_poll(0, 60, false);
    assert!(!p.due(60, 60) && p.due(91, 60) && p.due(120, 60));
    p.after_poll(120, 60, true);
    assert!(p.due(121, 60), "a change puts the PR back on every tick");
}
