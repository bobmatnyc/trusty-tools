//! #11826, parity window 8: the target is `fleet-poll.py`.
//! One regression test per change, each red on
//! origin/main 7cdf60451d. Synthetic panes and rows only.

mod common;
mod sched_support;

use std::fs;

use common::{key, record};
use sched_support::{T0, layout};
use trusty_architect::classify::{PaneState, evaluate, parse_pane};
use trusty_architect::inbox::cursor::Inbox;
use trusty_architect::sched::parity;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn rule() -> String {
    "─".repeat(40)
}

/// An idle pane whose transcript ends with `last`.
fn idle_with(last: &str) -> String {
    let r = rule();
    format!("⏺ Done.\n{last}\n\n{r}\n❯ \n{r}\n  ⏵⏵ bypass\n")
}

/// The same pane mid-turn: a background agent row makes it busy.
fn busy() -> String {
    let r = rule();
    format!(
        "⏺ Working.\n\n{r}\n❯ \n{r}\n  ⏵⏵ bypass\n  ◯ x  Doing things…  3m 2s · ↓ 12.0k tokens\n"
    )
}

fn step(capture: &str, ps: &mut PaneState, now: f64) -> Vec<String> {
    evaluate(&parse_pane(capture), ps, now, "tm-x", "%1")
        .into_iter()
        .filter(|a| a.kind == "idle")
        .map(|a| a.fingerprint)
        .collect()
}

/// fleet-poll.py:418-419: one not-idle read sets `idle_since` to None, so the
/// next idle read starts a new epoch, which alerts IDLE_AFTER later.
/// Red on origin/main: the 150 s grace kept the old epoch.
#[test]
fn window8_not_idle_read_resets_the_idle_epoch() {
    let t = 1_795_408_695.0;
    let mut ps = PaneState::default();
    let screen = idle_with("");
    assert!(step(&screen, &mut ps, t).is_empty());
    assert_eq!(step(&screen, &mut ps, t + 600.0).len(), 1);
    assert!(step(&busy(), &mut ps, t + 660.0).is_empty());
    assert_eq!(ps.idle_since, None, "the not-idle read resets the epoch");
    let hash = parse_pane(&screen).screen;
    // The new epoch is the first idle read after the blip.
    assert!(step(&screen, &mut ps, t + 720.0).is_empty());
    assert!(step(&screen, &mut ps, t + 1260.0).is_empty());
    let got = step(&screen, &mut ps, t + 1320.0);
    assert_eq!(got, [format!("since-1795409415-{hash}")]);
}

/// fleet-poll.py:416-417: the alert key is `since-<epoch>-<screen>`, so a new
/// screen on an epoch that already alerted is a new alert at once.
/// Red on origin/main: the settle rule held it until the screen had been idle
/// 600 s.
#[test]
fn window8_screen_change_on_an_alerted_epoch_alerts_at_once() {
    let t = 1_795_296_612.0;
    let mut ps = PaneState::default();
    let before = idle_with("⏺ Merged #12.");
    step(&before, &mut ps, t);
    assert_eq!(step(&before, &mut ps, t + 600.0).len(), 1);
    let after = idle_with("⏺ Started the release notes.");
    let hash = parse_pane(&after).screen;
    assert_ne!(parse_pane(&before).screen, hash);
    assert_eq!(
        step(&after, &mut ps, t + 660.0),
        [format!("since-1795296612-{hash}")]
    );
}

/// The six window-8 owner kinds, as fleet-poll.py's records name them.
const OWNER_KINDS: [&str; 6] = [
    "owner_feedback",
    "owner_unpark_due",
    "owner_command",
    "owner_interactive",
    "owner_effort",
    "steer",
];

/// #11881: the scheduler raises the window-8 owner kinds now, so parity
/// joins them like any other kind: a fingerprint on both sides is matched,
/// one on one side is scheduler-only or poller-only, none is counted apart.
/// Red on fed7d546fc: the known-absent exclusion dropped every such row.
#[test]
fn window8_owner_kinds_join_as_matched_or_one_sided_rows() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = layout(dir.path());
    fs::create_dir_all(dir.path().join("inbox"))?;
    let mut first = vec![key("tm-a", "ctx", "31")];
    // Every kind on both sides, plus a scheduler-only owner_command.
    for k in OWNER_KINDS {
        first.push(key("", k, "D1@x"));
    }
    first.push(key("", "owner_command", "S2@y"));
    let mut log = String::new();
    for i in 0..3 {
        let alerts = if i == 0 { first.clone() } else { vec![] };
        let r = record(T0 + 60 * i, alerts, vec![]);
        log += &format!("{}\n", serde_json::to_string(&r)?);
    }
    fs::write(l.shadow_log(), log)?;
    let ts = "2023-11-15T00:00:30Z";
    let row = |s: &str, k: &str, f: &str| {
        format!(
            "{{\"ts\": \"{ts}\", \"session\": \"{s}\", \"pane\": \"\", \"kind\": \"{k}\", \"fingerprint\": \"{f}\"}}\n"
        )
    };
    let mut rows = row("tm-a", "ctx", "31");
    for k in OWNER_KINDS {
        rows += &row("", k, "D1@x");
    }
    // A poller-only steer.
    rows += &row("", "steer", "L2@z");
    fs::write(l.alerts(), rows)?;
    fs::write(dir.path().join("inbox/triage.jsonl"), "")?;
    let rep = parity::load(&l, T0)?;
    assert_eq!(rep.alerts.matched, 7, "{rep:?}");
    assert_eq!(rep.alerts.scheduler_only, 1, "{rep:?}");
    assert_eq!(rep.alerts.poller_only, 1, "{rep:?}");
    let kinds = &rep.alerts_by_kind.kinds;
    for k in OWNER_KINDS {
        let matched = kinds.get(k).map(|c| c.matched);
        assert_eq!(matched, Some(1), "{k}: {kinds:?}");
    }
    let cmd = kinds.get("owner_command").map(|c| c.scheduler_only);
    assert_eq!(cmd, Some(1), "{kinds:?}");
    assert_eq!(kinds.get("steer").map(|c| c.poller_only), Some(1));
    let text = parity::render(&rep);
    assert!(!text.contains("known absent"), "{text}");
    Ok(())
}

/// The poller-only `c` row's id and its `pm-messages.jsonl` line (#13234).
const C: &str = "49e725834175";
const C_MSG: &str =
    r#"{"ts": "2023-11-15T00:01:20Z", "session": "mcp:c", "kind": "decision", "text": "c"}"#;

/// Writes the window-8 ack race. Scheduler-only `pm_message` alerts at T0,
/// each held by the live triage as answered except `f`: `a`'s ack comes
/// 500 s after the cycle start; `b`'s earliest ack or reply 45 s after (a
/// reply, its ack later); `e`'s earliest 60 s before (a reply), though its
/// ack is 50 s after; `f` has an ack 20 s after but no held row. Poller-only
/// `c` is held 40 s after its window starts; its message arrived at
/// 00:01:20, after that window's 00:01:00 start (#13234), and its id is
/// `sha1(C_MSG)[:12]`. `raced` false writes no held, ack or reply rows.
fn ack_race_fixture(dir: &std::path::Path, raced: bool) -> TestResult<parity::Report> {
    let l = layout(dir);
    fs::create_dir_all(dir.join("inbox"))?;
    let (a, b, c) = ("aaaaaaaaaaaa", "bbbbbbbbbbbb", C);
    let (e, f) = ("eeeeeeeeeeee", "ffffffffffff");
    let mut first = vec![key("tm-a", "ctx", "31")];
    for (s, id) in [("mcp:a", a), ("mcp:b", b), ("mcp:e", e), ("mcp:f", f)] {
        first.push(key(s, "pm_message", id));
    }
    let mut log = String::new();
    for i in 0..3 {
        let alerts = if i == 0 { first.clone() } else { vec![] };
        let r = record(T0 + 60 * i, alerts, vec![]);
        log += &format!("{}\n", serde_json::to_string(&r)?);
    }
    fs::write(l.shadow_log(), log)?;
    let alert = |ts: &str, s: &str, k: &str, f: &str| {
        format!(
            "{{\"ts\": \"2023-11-15T00:{ts}Z\", \"session\": \"{s}\", \"pane\": \"\", \
             \"kind\": \"{k}\", \"fingerprint\": \"{f}\"}}\n"
        )
    };
    let rows = alert("00:30", "tm-a", "ctx", "31") + &alert("01:30", "mcp:c", "pm_message", c);
    fs::write(l.alerts(), rows)?;
    let held = |ts: &str, s: &str, id: &str| {
        format!(
            "{{\"ts\": \"2023-11-15T00:{ts}Z\", \"id\": \"{id}\", \"kind\": \"pm_message\", \
             \"session\": \"{s}\", \"decision\": \"log\", \"path\": \"rule:pm_intake\", \
             \"reason\": \"mcp message already acked or replied\"}}\n"
        )
    };
    let ack = |ts: &str, id: &str| {
        format!("{{\"ts\": \"{ts}\", \"id\": \"{id}\", \"outcome\": \"o\"}}\n")
    };
    let (mut triage, mut acks, mut replies) = (String::new(), String::new(), String::new());
    if raced {
        triage = held("00:30", "mcp:a", a)
            + &held("08:20", "mcp:b", b)
            + &held("00:30", "mcp:e", e)
            + &held("01:40", "mcp:c", c);
        acks = ack("2023-11-15T00:08:20Z", a)
            + &ack("2023-11-15T00:09:00Z", b)
            + &ack("2023-11-15T00:00:50Z", e)
            + &ack("2023-11-15T00:00:20Z", f)
            + &ack("2023-11-15T00:01:50Z", c);
        replies = ack("2023-11-15T00:00:45Z", b) + &ack("2023-11-14T23:59:00Z", e);
    }
    fs::write(dir.join("inbox/triage.jsonl"), triage)?;
    fs::write(dir.join("inbox/pm-acks.jsonl"), acks)?;
    fs::write(dir.join("inbox/mcp-replies.jsonl"), replies)?;
    // #13234: the poller-only arm joins `c` to its message's arrival.
    fs::write(dir.join("inbox/pm-messages.jsonl"), format!("{C_MSG}\n"))?;
    // #11826: the shadow's recorded PM-intake reads (lap log).
    common::write_shadow_laps(dir, &common::SHADOW_LAPS_60_120)?;
    let inbox = Inbox {
        dir: dir.join("inbox"),
    };
    let ids: Vec<String> = inbox.messages().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, [C], "C is sha1(C_MSG)[:12]");
    Ok(parity::load(&l, T0)?)
}

/// The lines of `text` that carry the verdict's numbers.
fn verdict_lines(text: &str) -> Vec<&str> {
    let keep = [
        "alerts:",
        "wakes:",
        "alert match:",
        "wake match:",
        "verdict:",
    ];
    text.lines()
        .filter(|l| keep.iter().any(|k| l.starts_with(k)))
        .collect()
}

/// #11826 window 8, Dfp ruling ("Exclude them"): a scheduler-only
/// `pm_message` the live triage held as answered, whose earliest ack or
/// reply came 0-120 s after the shadow cycle start (`b`), and a poller-only
/// one acked before the next shadow read (`c`, #13234) leave the comparison
/// and are listed in the proof record; `a`, `e` and `f` stay in. Red on
/// origin/main: the report had no such line. Red on 4d31d49674: it timed
/// the triage row, not the ack, and counted `a` and `e`. Red on 2576574357:
/// the rows were counted, not excluded. Red on 9186fc5eff: `c` said `inferred`.
#[test]
fn window8_ack_raced_pm_messages_are_excluded_with_a_proof_record() -> TestResult {
    let (with, without) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let raced = ack_race_fixture(with.path(), true)?;
    let plain = ack_race_fixture(without.path(), false)?;
    let (text, base) = (parity::render(&raced), parity::render(&plain));
    let line = "pm_message ack-raced rows excluded (#11826 Dfp): alerts";
    let wakes = "wakes 0 (scheduler-only 0, poller-only 0)";
    let want = format!("{line} 2 (scheduler-only 1, poller-only 1), {wakes}\n");
    assert!(text.contains(&want), "{text}");
    let want = format!("{line} 0 (scheduler-only 0, poller-only 0), {wakes}\n");
    assert!(base.contains(&want), "{base}");
    assert_eq!(
        (plain.alerts.scheduler_only, plain.alerts.poller_only),
        (4, 1)
    );
    assert_eq!(raced.alerts.scheduler_only, 3, "{text}");
    assert_eq!(raced.alerts.poller_only, 0, "{text}");
    assert_eq!(raced.alerts.matched, plain.alerts.matched);
    assert_eq!(raced.wakes, plain.wakes);
    assert_eq!(verdict_lines(&text).len(), 5, "{text}");
    let th = trusty_architect::sched::cutover::Thresholds::default();
    let full = parity::render_by_kind(&raced, &th, Some(0));
    assert!(
        full.contains("  alerts scheduler-only bbbbbbbbbbbb@"),
        "{full}"
    );
    assert!(
        full.contains(&format!("  alerts poller-only {C}@")),
        "{full}"
    );
    // #11826 Architect ruling (b), and 2026-12-12: sched-only observed,
    // poller-only proven by the ack and the shadow's recorded intake read.
    let label = |id: &str| full.lines().find(|l| l.contains(id)).map(str::to_owned);
    let b = label("bbbbbbbbbbbb@").unwrap_or_default();
    let c = label(&format!("{C}@")).unwrap_or_default();
    assert!(b.contains(": observed: "), "{full}");
    assert!(
        c.contains(": proven: ") && !c.contains("observed"),
        "{full}"
    );
    for id in ["aaaaaaaaaaaa@", "eeeeeeeeeeee@", "ffffffffffff@"] {
        assert!(!full.contains(id), "{id}: {full}");
    }
    Ok(())
}
