//! #11826 read B: the relaxed pairing rules, their own counts, the strict
//! numbers beside them, and the one-sided rows they must leave alone.
//!
//! Why: the Architect's conditions on the read-B residuals: each relaxed
//! rule prints its own count and has a negative test (a real one-sided row
//! of its kind stays one-sided), a relaxed match is one-to-one, and strict
//! and relaxed numbers print side by side for one window.
//! What: `join` / `join_with` over synthetic events shaped like the read-B
//! rows (an idle episode split by a slot overrun, a fallback-label token
//! row one bucket from the Architect's), then `parity_relax::summary`.
//! Test: this file.

use std::collections::BTreeSet;

use trusty_architect::sched::parity::Counts;
use trusty_architect::sched::parity_join::{Event, join, join_with};
use trusty_architect::sched::parity_relax::{Relax, RelaxReport, Relaxed, summary, transcript_sid};
use trusty_architect::sched::shadow::EventKey;

/// A synthetic hour start.
const T: i64 = 1_800_000_000;

fn ev(ts: i64, iv: i64, session: &str, kind: &str, fp: &str) -> Event {
    Event::keyed(
        ts,
        iv,
        EventKey {
            session: session.to_owned(),
            kind: kind.to_owned(),
            fingerprint: fp.to_owned(),
        },
    )
}

fn all(_: i64) -> bool {
    true
}

fn sids(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| (*s).to_owned()).collect()
}

/// Read-B shape: the shadow split one episode across a slot overrun (heads
/// 124 s apart), the live poller folded it into one head on another screen.
/// Strict: the first shadow head is scheduler-only; relaxed: it pairs with
/// the live poller's folded raise, one idle-adjacent row.
#[test]
fn idle_adjacent_pairs_a_head_split_by_an_overrun() {
    let fp = |h: &str| format!("since-{}-{h}", T - 600);
    let shadow = [
        ev(T, 60, "tm-example-01", "idle", &fp("aaaa")),
        ev(T + 124, 60, "tm-example-01", "idle", &fp("bbbb")),
    ];
    let live = [
        ev(T + 50, 0, "tm-example-01", "idle", &fp("cccc")),
        ev(T + 144, 0, "tm-example-01", "idle", &fp("bbbb")),
    ];
    let none = BTreeSet::new();
    let strict = join_with(&shadow, &live, &all, true, Relax::NONE, &none);
    let c = strict.counts;
    assert_eq!((c.matched, c.scheduler_only, c.poller_only), (1, 1, 0));
    let j = join(&shadow, &live, &all, true);
    let c = j.counts;
    assert_eq!((c.matched, c.scheduler_only, c.poller_only), (2, 0, 0));
    assert_eq!(
        j.relaxed,
        Relaxed {
            idle_adjacent: 1,
            token_bucket: 0
        }
    );
}

/// Negative: a real one-sided idle head (the other side's idle for the
/// session is a later episode, another session's, or not adjacent) stays
/// one-sided.
#[test]
fn lone_idle_head_stays_one_sided_when_relaxed() {
    let shadow = [ev(T, 60, "tm-a", "idle", "since-9000-aaaa")];
    for live in [
        ev(T + 30, 0, "tm-a", "idle", "since-9900-bbbb"),
        ev(T + 30, 0, "tm-b", "idle", "since-9000-bbbb"),
        ev(T + 600, 0, "tm-a", "idle", "since-9000-bbbb"),
    ] {
        let j = join(&shadow, std::slice::from_ref(&live), &all, true);
        assert_eq!(
            (j.counts.scheduler_only, j.counts.poller_only),
            (1, 1),
            "{live:?}"
        );
        assert_eq!(j.relaxed, Relaxed::default());
    }
}

/// #11826 critic: one-to-one. Two shadow heads of one episode (an overrun
/// apart) against one live raise: one pairs, the duplicate stays one-sided.
#[test]
fn relaxed_match_is_one_to_one() {
    let shadow = [
        ev(T, 60, "tm-a", "idle", "since-9000-aaaa"),
        ev(T + 200, 60, "tm-a", "idle", "since-9000-bbbb"),
    ];
    let live = [ev(T + 100, 0, "tm-a", "idle", "since-9000-cccc")];
    let j = join(&shadow, &live, &all, true);
    let c = j.counts;
    assert_eq!((c.matched, c.scheduler_only, c.poller_only), (1, 1, 0));
    assert_eq!(j.relaxed.idle_adjacent, 1);
    // An event an exact pass already paired is no partner either.
    let shadow = [
        ev(T, 60, "tm-architect", "token", "ctx_main:300k"),
        ev(T + 60, 60, "tm-architect", "token", "ctx_main:300k"),
    ];
    let live = [
        ev(T + 10, 0, "tm-architect", "token", "ctx_main:300k"),
        ev(T + 200, 0, "proj:6e1a6f51", "token", "ctx_main:315k"),
    ];
    let j = join_with(&shadow, &live, &all, true, Relax::ALL, &sids(&["6e1a6f51"]));
    let c = j.counts;
    // The second Rust row is free: it pairs with the fallback row.
    assert_eq!((c.matched, c.scheduler_only, c.poller_only), (2, 0, 0));
    let j = join_with(
        &shadow[..1],
        &live,
        &all,
        true,
        Relax::ALL,
        &sids(&["6e1a6f51"]),
    );
    // Its only partner is paired already: the fallback row stays one-sided.
    assert_eq!((j.counts.poller_only, j.relaxed.token_bucket), (1, 0));
}

/// R2: an unpaired `tm-architect` 300k row and the fallback-label 315k row
/// of the Architect's own transcript, one PM bucket step apart, pair.
#[test]
fn token_bucket_pairs_the_architect_transcript_one_bucket_apart() {
    let detail = "ctx_main: ctx 315846 >= 315000 main out=200 -Users-x-architect/6e1a6f51-025b-4fc0-91dd-a3ab55badf37.jsonl";
    assert_eq!(transcript_sid(detail).as_deref(), Some("6e1a6f51"));
    let shadow = [ev(T, 60, "tm-architect", "token", "ctx_main:300k")];
    let live = [ev(
        T + 200,
        0,
        "proj-arch:6e1a6f51",
        "token",
        "ctx_main:315k",
    )];
    let none = BTreeSet::new();
    let strict = join_with(&shadow, &live, &all, true, Relax::NONE, &none);
    assert_eq!((strict.counts.matched, strict.counts.poller_only), (0, 1));
    let j = join_with(&shadow, &live, &all, true, Relax::ALL, &sids(&["6e1a6f51"]));
    let c = j.counts;
    assert_eq!((c.matched, c.scheduler_only, c.poller_only), (1, 0, 0));
    assert_eq!(
        j.relaxed,
        Relaxed {
            idle_adjacent: 0,
            token_bucket: 1
        }
    );
}

/// Negative: another transcript's fallback row, buckets more than one step
/// apart, a shared bucket, a PM session, and a row 20 cycles away all stay
/// one-sided.
#[test]
fn token_bucket_never_pairs_a_lone_fallback_row() {
    let own = sids(&["6e1a6f51"]);
    let arch = |fp: &str| ev(T, 60, "tm-architect", "token", fp);
    let label = |sid: &str, fp: &str| ev(T + 30, 0, &format!("proj:{sid}"), "token", fp);
    let cases = [
        // Another transcript next to an unrelated tm-architect row.
        (arch("ctx_main:300k"), label("0001abcd", "ctx_main:315k")),
        // 300k vs 400k: the PM buckets 315k and 350k lie between.
        (arch("ctx_main:300k"), label("6e1a6f51", "ctx_main:400k")),
        // 200k is a shared bucket, no PM level the Architect replaces.
        (arch("ctx_main:200k"), label("6e1a6f51", "ctx_main:315k")),
        // A PM session's row, not the Architect's.
        (
            ev(T, 60, "tm-proj", "token", "ctx_main:300k"),
            label("6e1a6f51", "ctx_main:315k"),
        ),
        // The Architect's row, 20 cycles away.
        (
            ev(T - 20 * 60, 60, "tm-architect", "token", "ctx_main:300k"),
            label("6e1a6f51", "ctx_main:315k"),
        ),
    ];
    for (s, l) in cases {
        let j = join_with(
            std::slice::from_ref(&s),
            std::slice::from_ref(&l),
            &all,
            true,
            Relax::ALL,
            &own,
        );
        assert_eq!(
            (j.counts.matched, j.relaxed.token_bucket),
            (0, 0),
            "{s:?} {l:?}"
        );
        assert_eq!(j.counts.poller_only, 1, "{l:?}");
    }
}

/// Condition 2: one window, strict and relaxed side by side, and each
/// rule's own count.
#[test]
fn relaxed_summary_prints_strict_and_relaxed_side_by_side() {
    let c = |matched, scheduler_only, poller_only| Counts {
        matched,
        scheduler_only,
        poller_only,
    };
    let r = RelaxReport {
        alerts: c(7, 3, 1),
        wakes: c(4, 0, 0),
        rules: (
            Relaxed {
                idle_adjacent: 2,
                token_bucket: 1,
            },
            Relaxed::default(),
        ),
        rows: Vec::new(),
    };
    let text = summary(&c(10, 1, 0), &c(4, 0, 0), &r);
    assert!(text.contains("relaxed idle-adjacent pairs (#11826; one session, since-epochs within 300 s, within 2 polls, screen hashes differ): alerts 2, wakes 0\n"), "{text}");
    assert!(text.contains("relaxed token-bucket pairs (#11826; an Architect transcript's ctx_main under the PM-bucket fallback label against tm-architect, one bucket step apart, within 15 cycles): alerts 1, wakes 0\n"), "{text}");
    assert!(text.contains("strict (relaxed rules off) alerts: matched 7 / scheduler-only 3 / poller-only 1, match 63.6%; wakes: matched 4 / scheduler-only 0 / poller-only 0, match 100.0%\n"), "{text}");
    assert!(text.contains("relaxed (verdict) alerts: matched 10 / scheduler-only 1 / poller-only 0, match 90.9%; wakes: matched 4 / scheduler-only 0 / poller-only 0, match 100.0%\n"), "{text}");
}
