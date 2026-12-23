//! Unit tests for the cleanup sweep's GitHub read budget (#12409).

use std::path::Path;

use chrono::Utc;

use super::*;
use crate::core::pr_cleanup::registry::CleanupScope;

fn entry(pr: u64) -> OpenedPr {
    OpenedPr {
        pr,
        repo: "acme/repo".to_string(),
        repo_root: Path::new("/repo").to_path_buf(),
        opened_at: Utc::now(),
        cleaned_at: None,
        scope: CleanupScope::Wide,
    }
}

fn prs(entries: &[OpenedPr]) -> Vec<u64> {
    entries.iter().map(|e| e.pr).collect()
}

#[test]
fn rate_limit_wording_is_recognised() {
    for m in [
        "GraphQL: API rate limit exceeded for user ID 123.",
        "You have exceeded a secondary rate limit. Please wait a few minutes.",
        "HTTP 403: You have triggered an abuse detection mechanism",
        "HTTP 429: Too Many Requests",
    ] {
        assert!(is_rate_limit(m), "not recognised: {m}");
    }
    for m in [
        "GraphQL: Could not resolve to a PullRequest with the number of 7.",
        "To get started with GitHub CLI, please run: gh auth login",
    ] {
        assert!(!is_rate_limit(m), "wrongly recognised: {m}");
    }
}

/// The bucket allows `burst` reads per tick, refills one per interval at the
/// next tick start, and never holds more than `burst`.
#[test]
fn the_bucket_caps_a_tick_and_refills_with_time() {
    let budget = ReadBudget::default();
    let t0 = Instant::now();
    let tick = |now: Instant| {
        budget.due(now, Vec::new());
        (0..100).filter(|_| budget.take(now)).count()
    };
    assert_eq!(tick(t0), READ_BURST as usize, "one tick spends the burst");
    assert_eq!(tick(t0 + READ_REFILL / 2), 0, "no token before a refill");
    assert_eq!(tick(t0 + READ_REFILL), 1, "one token per refill interval");
    // A day later the bucket is full again — and no fuller.
    assert_eq!(
        tick(t0 + Duration::from_secs(24 * 60 * 60)),
        READ_BURST as usize
    );
    // Within a tick, take never refills.
    let t2 = t0 + Duration::from_secs(48 * 60 * 60);
    assert!(!budget.take(t2), "no refill without a tick start");
}

/// Worst case over an hour of five-minute ticks: the burst plus the refill.
#[test]
fn an_hour_of_ticks_reads_at_most_the_hourly_bound() {
    let budget = ReadBudget::default();
    let t0 = Instant::now();
    let mut reads = 0;
    for tick in 0..12u32 {
        let now = t0 + Duration::from_secs(300) * tick;
        budget.due(now, Vec::new());
        reads += (0..1000).filter(|_| budget.take(now)).count();
    }
    // 15 at t=0, then 15 per five minutes for the 11 ticks after it.
    assert_eq!(reads, 15 * 12, "reads in one hour: {reads}");
}

#[test]
fn a_not_merged_entry_backs_off_and_doubles() {
    let budget = ReadBudget::default();
    let t0 = Instant::now();
    let e = entry(1);
    assert_eq!(prs(&budget.due(t0, vec![e.clone()])), vec![1]);
    budget.record_miss(t0, &e);
    assert!(budget.due(t0 + MISS_BASE / 2, vec![e.clone()]).is_empty());
    let t1 = t0 + MISS_BASE;
    assert_eq!(prs(&budget.due(t1, vec![e.clone()])), vec![1]);
    budget.record_miss(t1, &e);
    assert!(
        budget.due(t1 + MISS_BASE, vec![e.clone()]).is_empty(),
        "the second miss doubles the wait"
    );
    assert_eq!(
        prs(&budget.due(t1 + MISS_BASE * 2, vec![e.clone()])),
        vec![1]
    );
    for _ in 0..20 {
        budget.record_miss(t1, &e);
    }
    assert_eq!(prs(&budget.due(t1 + MISS_MAX, vec![e])), vec![1], "capped");
}

#[test]
fn a_capped_tick_reads_the_least_recently_read_first() {
    let budget = ReadBudget::default();
    let t0 = Instant::now();
    let all: Vec<_> = (1..=4).map(entry).collect();
    budget.record_miss(t0, &all[0]);
    budget.record_miss(t0 + Duration::from_secs(1), &all[1]);
    let later = t0 + MISS_MAX;
    // Never-read entries first in registry order, then oldest read first.
    assert_eq!(prs(&budget.due(later, all.clone())), vec![3, 4, 1, 2]);
    // A cleaned entry drops out of the pending list and its history goes.
    budget.forget(&all[0]);
    assert_eq!(prs(&budget.due(later, all)), vec![1, 3, 4, 2]);
}

#[test]
fn a_rate_limit_suspends_reads_and_doubles() {
    let budget = ReadBudget::default();
    let t0 = Instant::now();
    assert_eq!(budget.record_rate_limit(t0), RATE_LIMIT_BASE);
    assert!(!budget.take(t0 + RATE_LIMIT_BASE / 2), "suspended");
    let t1 = t0 + RATE_LIMIT_BASE;
    assert!(budget.take(t1), "the window lifts on its own");
    assert_eq!(budget.record_rate_limit(t1), RATE_LIMIT_BASE * 2);
    budget.record_answer();
    assert_eq!(
        budget.record_rate_limit(t1),
        RATE_LIMIT_BASE,
        "an answer clears the strikes"
    );
    for _ in 0..20 {
        budget.record_rate_limit(t1);
    }
    assert_eq!(budget.record_rate_limit(t1), RATE_LIMIT_MAX);
}

#[test]
fn a_read_error_is_logged_once_per_wording_per_window() {
    let budget = ReadBudget::default();
    let t0 = Instant::now();
    let a = "Could not resolve to a PullRequest with the number of 7.";
    let b = "Could not resolve to a PullRequest with the number of 12345.";
    assert!(budget.should_log_error(t0, a));
    assert!(
        !budget.should_log_error(t0, b),
        "digit runs fold to one key"
    );
    assert!(budget.should_log_error(t0, "connection reset by peer"));
    assert!(
        budget.should_log_error(t0 + ERROR_LOG_WINDOW, b),
        "window over"
    );
}

#[test]
fn the_missing_root_count_is_logged_only_when_it_changes() {
    let budget = ReadBudget::default();
    assert!(!budget.should_log_missing_roots(0));
    assert!(budget.should_log_missing_roots(1649));
    assert!(!budget.should_log_missing_roots(1649));
    assert!(budget.should_log_missing_roots(1650));
    assert!(!budget.should_log_missing_roots(0), "zero is not news");
    assert!(budget.should_log_missing_roots(1650), "but a return is");
}
