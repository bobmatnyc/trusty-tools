//! #11826 Architect ruling (2026-12-12 03:32Z): a row leaves the match
//! percent only when timestamps prove its race; an inferred race, a row at
//! the window's end edge and a live row in a failed shadow slot stay counted
//! and are listed. Synthetic sessions, ids and times only.
//!
//! The fixture: 60 s shadow cycles at 00:00 (ok), 00:01 (failed record),
//! 00:02 (`runs.jsonl` timeout, no record), 00:03 (ok, raises `owner_answer`
//! `Dsh` and `Dsx`) and 00:04 (ok, started 00:04:05, raises `ctx` `e1`).
//! Live `pm_message` rows: `X` (the brief's case: live 00:03:05, message
//! +15 s, ack +40 s, next ok shadow start +60 s), `Y` (acked 140 s after the
//! live row, before the next ok shadow start) and `Z` (acked inside the next
//! ok shadow cycle). Live `ctx` `f1` sits in the failed slot; live
//! `question` `q1` and shadow `e1` sit at the window's end edge. The
//! shadow lap log (#11826) bounds the 00:03:00 cycle's PM-intake read to
//! 00:03:06.990-00:03:13.010 and the 00:04:05 cycle's to
//! 00:04:09.490-00:04:11.010.

mod common;
mod sched_support;

use std::fs;
use std::path::Path;

use common::{key, record};
use sched_support::{T0, layout};
use trusty_architect::inbox::cursor::Inbox;
use trusty_architect::sched::cutover::Thresholds;
use trusty_architect::sched::parity;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// `sha1(X_MSG)[:12]`, and so on; checked against the inbox by `messages`.
const X: &str = "892cc555bdc6";
const X_MSG: &str =
    r#"{"ts": "2023-11-15T00:03:20Z", "session": "mcp:x", "kind": "decision", "text": "x"}"#;
const Y: &str = "4de4ddbc12fa";
const Y_MSG: &str =
    r#"{"ts": "2023-11-15T00:00:40Z", "session": "mcp:y", "kind": "decision", "text": "y"}"#;
const Z: &str = "ce683ab6c4f9";
const Z_MSG: &str =
    r#"{"ts": "2023-11-15T00:03:20Z", "session": "mcp:z", "kind": "decision", "text": "z"}"#;
/// Answered after the live owner read's bound (00:02:49.010): raced.
const DSH: &str = "Dsh@2023-11-15T00:02:52.380Z";
/// Answered before that bound: no proof, counted.
const DSX: &str = "Dsx@2023-11-15T00:02:48.500Z";

fn iso(hms: &str) -> String {
    format!("2023-11-15T{hms}Z")
}

fn alert_row(hms: &str, s: &str, k: &str, f: &str) -> String {
    format!(
        "{{\"ts\": \"{}\", \"session\": \"{s}\", \"pane\": \"\", \"kind\": \"{k}\", \"fingerprint\": \"{f}\"}}\n",
        iso(hms)
    )
}

fn ack_row(hms: &str, id: &str) -> String {
    format!(
        "{{\"ts\": \"{}\", \"id\": \"{id}\", \"outcome\": \"o\"}}\n",
        iso(hms)
    )
}

fn run_row(slot: i64, start: i64, end: i64, outcome: &str) -> String {
    format!(
        "{{\"ts\": \"x\", \"job\": \"poll\", \"slot\": {slot}, \"start\": {start}, \"end\": {end}, \"exit\": 0, \"outcome\": \"{outcome}\"}}\n"
    )
}

/// One `poll-phases.jsonl` record: the cycle ended at `end` after `total`
/// s; 7 s of laps ran after `owner_alerts` (deps, fleet_alerts, triage,
/// wake), so the owner read was no later than `end` + 1 s - 7 s.
fn phases_row(end: &str) -> String {
    format!(
        "{{\"ts\": \"{}\", \"phases\": {{\"panes\": 2.0, \"pane_scan\": 5.0, \"owner_alerts\": 11.0, \
         \"deps\": 1.0, \"fleet_alerts\": 3.0, \"triage\": 2.0, \"wake\": 1.0}}, \"total\": 25.0}}\n",
        iso(end)
    )
}

/// The shadow lap log's two records (#11826): the 00:03:00 cycle ended in
/// second 00:03:15 after 10 s, its intake lap after 2 s of laps and before
/// 3 s; the 00:04:05 cycle ended in second 00:04:20 after 15 s, its intake
/// lap after 4.5 s and before 10 s.
const SHADOW_LAPS: [&str; 2] = [
    r#"{"ts": "2023-11-15T00:03:15Z", "phases": {"panes": 1.0, "pane_scan": 1.0, "events_pm_intake": 0.5, "host": 2.0, "wake": 1.0}, "total": 10.0}"#,
    r#"{"ts": "2023-11-15T00:04:20Z", "phases": {"panes": 1.5, "pane_scan": 3.0, "events_pm_intake": 0.5, "host": 4.0, "owner_alerts": 2.0, "deps": 1.0, "triage": 2.0, "wake": 1.0}, "total": 15.0}"#,
];

/// Writes `lines` as the shadow's `local/meta/shadow/poll-phases.jsonl`.
fn shadow_laps(dir: &Path, lines: &[&str]) -> TestResult {
    let shadow = layout(dir).shadow_dir();
    fs::create_dir_all(&shadow)?;
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    fs::write(shadow.join("poll-phases.jsonl"), text)?;
    Ok(())
}

/// Writes `inbox/pm-messages.jsonl` and checks each id is the inbox's own
/// `sha1(line)[:12]`.
fn messages(dir: &Path) -> TestResult {
    let text = format!("{Y_MSG}\n{X_MSG}\n{Z_MSG}\n");
    fs::write(dir.join("inbox/pm-messages.jsonl"), text)?;
    let inbox = Inbox {
        dir: dir.join("inbox"),
    };
    let ids: Vec<String> = inbox.messages().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, [Y, X, Z], "the ids are sha1(line)[:12]");
    Ok(())
}

/// The fixture in the module doc; `phases` false writes no
/// `poll-phases.jsonl`, so the live owner read cannot be bounded.
fn fixture(dir: &Path, phases: bool) -> TestResult<parity::Report> {
    let l = layout(dir);
    fs::create_dir_all(dir.join("inbox"))?;
    fs::create_dir_all(dir.join("local/meta"))?;
    let mut failed = record(T0 + 60, vec![], vec![]);
    failed.ok = false;
    failed.error = Some("exit Some(1)".to_owned());
    let owner = [DSH, DSX].map(|f| key("", "owner_answer", f)).to_vec();
    let mut last = record(T0 + 240, vec![key("tm-e", "ctx", "e1")], vec![]);
    last.ts = iso("00:04:05");
    let records = [
        record(T0, vec![], vec![]),
        failed,
        record(T0 + 180, owner, vec![]),
        last,
    ];
    let mut log = String::new();
    for r in &records {
        log += &format!("{}\n", serde_json::to_string(r)?);
    }
    fs::write(l.shadow_log(), log)?;
    let runs = run_row(T0, T0, T0 + 20, "ok")
        + &run_row(T0 + 60, T0 + 60, T0 + 70, "fail")
        + &run_row(T0 + 120, T0 + 120, T0 + 180, "timeout")
        + &run_row(T0 + 180, T0 + 180, T0 + 200, "ok")
        + &run_row(T0 + 240, T0 + 245, T0 + 265, "ok");
    fs::write(l.runs(), runs)?;
    let rows = alert_row("00:00:30", "mcp:y", "pm_message", Y)
        + &alert_row("00:01:30", "tm-f", "ctx", "f1")
        + &alert_row("00:03:05", "mcp:x", "pm_message", X)
        + &alert_row("00:03:05", "mcp:z", "pm_message", Z)
        + &alert_row("00:04:30", "tm-q", "question", "q1");
    fs::write(l.alerts(), rows)?;
    messages(dir)?;
    let acks = ack_row("00:02:50", Y) + &ack_row("00:03:45", X) + &ack_row("00:04:10", Z);
    fs::write(dir.join("inbox/pm-acks.jsonl"), acks)?;
    if phases {
        // The 00:02:30 cycle is the last one that may have started by the
        // 00:03:00 shadow start; the 00:01:30 and 00:03:30 cycles are not.
        let text = phases_row("00:01:55") + &phases_row("00:02:55") + &phases_row("00:03:55");
        fs::write(dir.join("inbox/poll-phases.jsonl"), text)?;
    }
    shadow_laps(dir, &SHADOW_LAPS)?;
    Ok(parity::load(&l, T0)?)
}

/// The `--by-kind` report text.
fn full(rep: &parity::Report) -> String {
    parity::render_by_kind(rep, &Thresholds::default(), Some(0))
}

/// The brief's case and the ruling's pm_message rule: a poller-only `mcp:*`
/// `pm_message` whose earliest ack predates the recorded PM-intake read of
/// the first ok shadow cycle to read the queue after the message arrived is
/// proven raced and excluded, with no cap on the ack's distance from the
/// live row. #11826: the read is the shadow lap log's intake bound.
/// Red on 9186fc5eff: `X` was excluded as `inferred` (the label fails), and
/// `Y` (ack 140 s after the live row, over the old 120 s cap) was counted,
/// so poller-only was 3 and the summary said `alerts 1`.
#[test]
fn race_rules_exclude_a_pm_message_the_ack_beat_to_the_shadow_read() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    assert_eq!(rep.alerts.poller_only, 2, "X, Y out; Z, q1 in: {rep:?}");
    let text = full(&rep);
    assert!(
        text.contains("pm_message ack-raced rows excluded (#11826 Dfp): alerts 2 (scheduler-only 0, poller-only 2), wakes 0 (scheduler-only 0, poller-only 0)\n"),
        "{text}"
    );
    let x = format!(
        "  alerts poller-only {X}@2023-11-15T00:03:05Z mcp:x: proven: message arrived 2023-11-15T00:03:20Z; earliest ack or reply 2023-11-15T00:03:45Z, before the PM-intake read 2023-11-15T00:04:09.490Z-2023-11-15T00:04:11.010Z of the shadow cycle starting 2023-11-15T00:04:05Z, the first to read the queue after the arrival, so that read held it as answered\n"
    );
    assert!(text.contains(&x), "{text}");
    Ok(())
}

/// #11826 (a): `Y`'s ack (00:02:50) came before the earliest bound
/// (00:03:06.990) of the 00:03:00 cycle's `events_pm_intake` lap in the
/// shadow lap log, so that read held it: proven and excluded.
/// Red on 823a38d143 only in its evidence: `Y` was proven by the cycle
/// start, not by a recorded read.
#[test]
fn shadow_laps_prove_a_pm_message_the_ack_beat_to_the_intake() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    let text = parity::render(&rep);
    let y = format!(
        "  alerts poller-only {Y}@2023-11-15T00:00:30Z mcp:y: proven: message arrived 2023-11-15T00:00:40Z; earliest ack or reply 2023-11-15T00:02:50Z, before the PM-intake read 2023-11-15T00:03:06.990Z-2023-11-15T00:03:13.010Z of the shadow cycle starting 2023-11-15T00:03:00Z, the first to read the queue after the arrival, so that read held it as answered\n"
    );
    assert!(text.contains(&y), "{text}");
    assert_eq!(rep.shadow_laps_unreadable, 0, "{rep:?}");
    Ok(())
}

/// #11826 (a), the Architect's 2026-12-16 scope ruling: with no recorded
/// intake read (no shadow lap log, no record `pm_intake`) an ack before the
/// reading cycle's start no longer proves the race: `X` and `Y` stay counted
/// and are listed. Red on 823a38d143: both were excluded on the cycle start.
#[test]
fn shadow_laps_missing_keep_the_pm_message_counted() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let l = layout(dir.path());
    fs::remove_file(l.shadow_dir().join("poll-phases.jsonl"))?;
    let rep = parity::load(&l, T0)?;
    let pm = rep.alerts_by_kind.kinds.get("pm_message").copied();
    assert_eq!(
        pm.map(|c| c.poller_only),
        Some(3),
        "X, Y, Z counted: {rep:?}"
    );
    assert!(rep.ack_races.is_empty(), "{:?}", rep.ack_races);
    let text = parity::render(&rep);
    for (id, at) in [(X, "00:03:05"), (Y, "00:00:30")] {
        let head = format!("  possible race: alerts poller-only {id}@2023-11-15T{at}Z mcp:");
        let line = text.lines().find(|l| l.starts_with(&head));
        assert!(
            line.is_some_and(|l| l.ends_with("but its PM-intake read is not logged")),
            "{id}: {line:?}\n{text}"
        );
    }
    Ok(())
}

/// #11826 (a) fail-open check: an unreadable shadow lap-log line is counted
/// and its cycle (00:04:05) proves no read, so `X` stays counted and listed.
#[test]
fn shadow_laps_unreadable_line_is_counted_and_proves_nothing() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    shadow_laps(dir.path(), &[SHADOW_LAPS[0], "{\"ts\": \"x\"}"])?;
    let rep = parity::load(&layout(dir.path()), T0)?;
    assert_eq!(rep.shadow_laps_unreadable, 1, "{rep:?}");
    let raced = |id: &str| {
        rep.ack_races
            .iter()
            .any(|r| r.row.fingerprint.as_deref() == Some(id))
    };
    assert!(!raced(X) && raced(Y), "{:?}", rep.ack_races);
    let text = parity::render(&rep);
    assert!(
        text.contains("shadow lap-log lines unreadable (#11826): 1 "),
        "{text}"
    );
    let head = format!("  possible race: alerts poller-only {X}@2023-11-15T00:03:05Z mcp:x: ");
    assert!(text.contains(&head), "{text}");
    Ok(())
}

/// An ack in the second of that shadow cycle's intake read is only
/// inferred (#11826: the lap log bounds the read to 00:04:09.490-00:04:11.010).
/// `Z` stays counted and is listed as a possible race with its times.
/// Red on 9186fc5eff: no listed section.
#[test]
fn race_rules_count_and_list_an_ack_inside_the_shadow_cycle() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    let text = full(&rep);
    let z = format!(
        "  possible race: alerts poller-only {Z}@2023-11-15T00:03:05Z mcp:z: message arrived 2023-11-15T00:03:20Z; earliest ack or reply 2023-11-15T00:04:10Z, in the second of the PM-intake read 2023-11-15T00:04:09.490Z-2023-11-15T00:04:11.010Z of the shadow cycle starting 2023-11-15T00:04:05Z\n"
    );
    assert!(text.contains(&z), "{text}");
    let record: String = text
        .lines()
        .skip_while(|l| !l.starts_with("ack-raced proof record"))
        .skip(1)
        .take_while(|l| l.starts_with("  "))
        .collect();
    assert!(!record.contains(Z), "Z is not excluded: {record}");
    let pm = rep.alerts_by_kind.kinds.get("pm_message").copied();
    assert_eq!(pm.map(|c| c.poller_only), Some(1), "Z counted: {rep:?}");
    Ok(())
}

/// The 2026-11-28 owner_answer ruling: a scheduler-only `owner_answer`
/// whose `answered_at` is after the latest possible owner read of the live
/// cycle that may have started by the shadow cycle start is excluded, with
/// the times that prove it; one answered before that bound stays counted.
/// Red on 9186fc5eff: `Dsh` was counted (scheduler-only 3) and the report
/// had no owner_answer line.
#[test]
fn race_rules_exclude_an_owner_answer_answered_after_the_live_read() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    assert_eq!(rep.alerts.scheduler_only, 2, "Dsh out: {rep:?}");
    let text = full(&rep);
    assert!(
        text.contains("owner_answer raced rows excluded (#11826): alerts 1, wakes 0\n"),
        "{text}"
    );
    let dsh = format!(
        "  alerts scheduler-only {DSH}@2023-11-15T00:03:00Z -: proven: answered 2023-11-15T00:02:52.380Z; the live cycle that started no earlier than 2023-11-15T00:02:29.990Z read the owner queue no later than 2023-11-15T00:02:49.010Z (poll-phases end 2023-11-15T00:02:55Z + 1 s - 7.000 s of laps after owner_alerts); the shadow cycle starting 2023-11-15T00:03:00Z raised it\n"
    );
    assert!(text.contains(&dsh), "{text}");
    assert!(
        text.contains("owner_answer raced proof record (#11826): 1 rows excluded\n"),
        "{text}"
    );
    assert!(
        !text.contains(&format!("{DSX}@2023-11-15T00:03:00Z -: proven")),
        "{text}"
    );
    Ok(())
}

/// With no `poll-phases.jsonl` the live read cannot be bounded, so no
/// `owner_answer` row leaves the comparison.
/// Red on 9186fc5eff: the report had no owner_answer line.
#[test]
fn race_rules_keep_an_owner_answer_when_the_live_read_is_unbounded() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), false)?;
    assert_eq!(rep.alerts.scheduler_only, 3, "Dsh, Dsx, e1 in: {rep:?}");
    let text = parity::render(&rep);
    assert!(
        text.contains("owner_answer raced rows excluded (#11826): alerts 0, wakes 0\n"),
        "{text}"
    );
    Ok(())
}

/// Rows within one poll interval of the window's end, and a live row in a
/// failed shadow slot, are listed apart and keep their counts; the failed
/// slot's row was never counted and is labelled so.
/// Red on 9186fc5eff: no listed line or section. #13397: red on e471b9e0c1,
/// the header said the failed-slot row was still counted.
#[test]
fn race_rules_list_edge_and_failed_run_rows_without_excluding_them() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    let text = full(&rep);
    assert!(
        text.contains("listed, still counted (#11826): possible race 1, not a race 0, window edge 2\nlisted, not counted (#13397): not compared (failed shadow run) 1\n"),
        "{text}"
    );
    for line in [
        "  window edge: alerts scheduler-only e1@2023-11-15T00:04:00Z tm-e: within one poll interval (60 s) of the window end 2023-11-15T00:05:00Z\n",
        "  window edge: alerts poller-only q1@2023-11-15T00:04:30Z tm-q: within one poll interval (60 s) of the window end 2023-11-15T00:05:00Z\n",
        "  not compared (failed shadow run): alerts poller-only f1@2023-11-15T00:01:30Z tm-f: in the failed shadow slot 2023-11-15T00:01:00Z (exit Some(1)); no ok shadow cycle covers it\n",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    // Listing moves no count: e1 and q1 stay one-sided, f1 was never in.
    let kinds = &rep.alerts_by_kind.kinds;
    assert_eq!(kinds.get("ctx").map(|c| c.scheduler_only), Some(1));
    assert_eq!(kinds.get("question").map(|c| c.poller_only), Some(1));
    assert_eq!(kinds.get("ctx").map(|c| c.poller_only), Some(0));
    assert_eq!(rep.failed_cycles, 1, "{rep:?}");
    Ok(())
}

/// #11826 follow-up A: the plain report, without `--by-kind`, lists every
/// excluded and every listed row in full.
/// Red on 614db4d287: the rows printed only with `--by-kind`.
#[test]
fn race_rules_print_every_row_without_by_kind() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    let text = parity::render(&rep);
    let rows = [
        format!("  alerts poller-only {X}@2023-11-15T00:03:05Z mcp:x: proven: "),
        format!("  alerts poller-only {Y}@2023-11-15T00:00:30Z mcp:y: proven: "),
        format!("  alerts scheduler-only {DSH}@2023-11-15T00:03:00Z -: proven: "),
        format!("  possible race: alerts poller-only {Z}@2023-11-15T00:03:05Z mcp:z: "),
        "  window edge: alerts scheduler-only e1@2023-11-15T00:04:00Z tm-e: ".to_owned(),
        "  window edge: alerts poller-only q1@2023-11-15T00:04:30Z tm-q: ".to_owned(),
        "  not compared (failed shadow run): alerts poller-only f1@".to_owned(),
    ];
    for row in &rows {
        assert_eq!(text.matches(row.as_str()).count(), 1, "{row}\n{text}");
    }
    // `--by-kind` adds the per-kind section and repeats no row.
    let full = full(&rep);
    for row in &rows {
        assert_eq!(full.matches(row.as_str()).count(), 1, "{row}\n{full}");
    }
    Ok(())
}

/// #11826 fix round: a scheduler-only `owner_answer` row is kept and listed
/// as a possible race, not excluded: `Dsh` stays counted.
fn assert_dsh_kept(rep: &parity::Report) {
    assert_eq!(rep.alerts.scheduler_only, 3, "Dsh, Dsx, e1 in: {rep:?}");
    let text = parity::render(rep);
    let head = format!(
        "  possible race: alerts scheduler-only {DSH}@2023-11-15T00:03:00Z -: owner answer not proven: "
    );
    assert!(text.contains(&head), "{text}");
    assert!(
        text.contains("owner_answer raced rows excluded (#11826): alerts 0, wakes 0\n"),
        "{text}"
    );
}

/// Critic HIGH 1: the only phases record ended 65 s before the shadow
/// start, more than one 60 s poll interval: a gap, so its read bound is
/// stale proof. Red on 102b9986a0: `Dsh` was excluded on it.
#[test]
fn race_rules_keep_an_owner_answer_across_a_phases_gap() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let path = dir.path().join("inbox/poll-phases.jsonl");
    fs::write(path, phases_row("00:01:55"))?;
    let rep = parity::load(&layout(dir.path()), T0)?;
    assert_dsh_kept(&rep);
    Ok(())
}

/// Critic HIGH 2: one `poll-phases.jsonl` line whose `ts` does not parse
/// (an offset other than UTC) is counted and printed, and no owner_answer
/// row is proven while it is. Red on 102b9986a0: the line was dropped
/// silently and `Dsh` excluded.
#[test]
fn race_rules_keep_an_owner_answer_when_a_phases_line_is_unreadable() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let path = dir.path().join("inbox/poll-phases.jsonl");
    let bad = r#"{"ts": "2023-11-15T00:02:58+01:00", "phases": {}, "total": 1.0}"#;
    fs::write(&path, fs::read_to_string(&path)? + bad + "\n")?;
    let rep = parity::load(&layout(dir.path()), T0)?;
    assert_dsh_kept(&rep);
    let text = parity::render(&rep);
    assert!(
        text.contains(
            "proof inputs unreadable (#11826): poll-phases.jsonl 1, shadow start times 0\n"
        ),
        "{text}"
    );
    Ok(())
}

/// Critic HIGH 2: a shadow record whose `ts` does not parse no longer falls
/// back to its slot; it is counted and no owner_answer row is proven.
/// Red on 102b9986a0: the slot stood in for the start and `Dsh` was excluded.
#[test]
fn race_rules_keep_an_owner_answer_when_a_shadow_start_is_unreadable() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let l = layout(dir.path());
    let log = fs::read_to_string(l.shadow_log())?;
    let at = r#""ts":"2023-11-15T00:03:00Z""#;
    assert!(log.contains(at), "{log}");
    fs::write(l.shadow_log(), log.replace(at, r#""ts":"x""#))?;
    let rep = parity::load(&l, T0)?;
    assert_dsh_kept(&rep);
    let text = parity::render(&rep);
    assert!(
        text.contains(
            "proof inputs unreadable (#11826): poll-phases.jsonl 0, shadow start times 1\n"
        ),
        "{text}"
    );
    Ok(())
}

/// Critic MEDIUM 3: `answered_at` after the shadow cycle's logged end
/// cannot have been read by that cycle, so the row stays counted.
/// Red on 102b9986a0: no end check, `Dsh` excluded.
#[test]
fn race_rules_keep_an_owner_answer_answered_after_the_shadow_end() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let l = layout(dir.path());
    let runs = fs::read_to_string(l.runs())?;
    let ok_c3 = format!("\"start\": {}, \"end\": {},", T0 + 180, T0 + 200);
    let early = format!("\"start\": {}, \"end\": {},", T0 + 180, T0 + 170);
    assert!(runs.contains(&ok_c3), "{runs}");
    fs::write(l.runs(), runs.replace(&ok_c3, &early))?;
    let rep = parity::load(&l, T0)?;
    assert_dsh_kept(&rep);
    Ok(())
}

/// `sha1(W_MSG)[:12]`: a message whose arrival is after its own ack.
const W: &str = "25e1c5b15c1c";
const W_MSG: &str =
    r#"{"ts": "2023-11-15T00:03:50Z", "session": "mcp:w", "kind": "decision", "text": "w"}"#;

/// Critic LOW 4: an ack before the message's arrival proves nothing about
/// the shadow read, so the poller-only row stays counted and is listed.
/// Red on 102b9986a0: `W` was excluded (poller-only 2).
#[test]
fn race_rules_keep_a_pm_message_acked_before_it_arrived() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let l = layout(dir.path());
    let inbox = dir.path().join("inbox");
    let add = |name: &str, line: &str| -> TestResult {
        let path = inbox.join(name);
        fs::write(&path, fs::read_to_string(&path)? + line)?;
        Ok(())
    };
    add(
        "alerts.jsonl",
        &alert_row("00:03:05", "mcp:w", "pm_message", W),
    )?;
    add("pm-messages.jsonl", &format!("{W_MSG}\n"))?;
    add("pm-acks.jsonl", &ack_row("00:03:40", W))?;
    let rep = parity::load(&l, T0)?;
    assert_eq!(rep.alerts.poller_only, 3, "Z, q1, W in: {rep:?}");
    let text = parity::render(&rep);
    let head = format!("  possible race: alerts poller-only {W}@2023-11-15T00:03:05Z mcp:w: ");
    assert!(text.contains(&head), "{text}");
    Ok(())
}

// --- #13397: the shadow's logged PM-intake read ------------------------------

/// Rewrites the shadow log, setting `pm_intake` on the record of each slot,
/// and `extra` (session, fingerprint) as a `pm_message` alert key on it.
/// JSON edits only, so the test compiles against a record without the field.
fn with_intake(
    dir: &Path,
    reads: &[(i64, serde_json::Value)],
    extra: Option<(i64, &str, &str)>,
) -> TestResult<parity::Report> {
    let l = layout(dir);
    let mut out = String::new();
    for line in fs::read_to_string(l.shadow_log())?.lines() {
        let mut v: serde_json::Value = serde_json::from_str(line)?;
        for (slot, read) in reads {
            if v["slot"].as_i64() == Some(*slot) {
                v["pm_intake"] = read.clone();
            }
        }
        if let Some((_, session, fp)) = extra.filter(|e| v["slot"].as_i64() == Some(e.0)) {
            let k =
                serde_json::json!({"session": session, "kind": "pm_message", "fingerprint": fp});
            let a = serde_json::json!({"session": session, "kind": "pm_message"});
            v["alert_keys"].as_array_mut().ok_or("alert_keys")?.push(k);
            v["alerts"].as_array_mut().ok_or("alerts")?.push(a);
        }
        out += &format!("{v}\n");
    }
    fs::write(l.shadow_log(), out)?;
    Ok(parity::load(&l, T0)?)
}

/// A logged intake read from `ts` to `end` (`HH:MM:SS.mmm`).
fn read(ts: &str, end: &str) -> serde_json::Value {
    serde_json::json!({"ts": iso(ts), "end": iso(end)})
}

/// #13397 AC2: `Z`'s ack (00:04:10) lands inside its shadow cycle
/// (00:04:05-00:04:25) but before that cycle's logged intake read
/// (00:04:15), so the read held it as answered: proven and excluded.
/// Red on e471b9e0c1: `Z` stayed a possible race and was counted.
#[test]
fn intake_record_proves_an_ack_before_the_shadow_read() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let reads = [
        (T0 + 180, read("00:03:10.000", "00:03:10.020")),
        (T0 + 240, read("00:04:15.000", "00:04:15.040")),
    ];
    let rep = with_intake(dir.path(), &reads, None)?;
    let pm = rep.alerts_by_kind.kinds.get("pm_message").copied();
    assert_eq!(pm.map(|c| c.poller_only), Some(0), "X, Y, Z out: {rep:?}");
    let text = parity::render(&rep);
    let z = format!(
        "  alerts poller-only {Z}@2023-11-15T00:03:05Z mcp:z: proven: message arrived 2023-11-15T00:03:20Z; earliest ack or reply 2023-11-15T00:04:10Z, before the PM-intake read 2023-11-15T00:04:15.000Z-2023-11-15T00:04:15.040Z of the shadow cycle starting 2023-11-15T00:04:05Z, the first to read the queue after the arrival, so that read held it as answered\n"
    );
    assert!(text.contains(&z), "{text}");
    assert!(
        !text.contains("possible race: alerts poller-only"),
        "{text}"
    );
    Ok(())
}

/// #13397 AC2: the logged intake read (00:04:08) came before `Z`'s ack
/// (00:04:10), so the shadow read the message unacked: not a race, listed
/// and counted.
/// Red on e471b9e0c1: `Z` was listed as a possible race.
#[test]
fn intake_record_rules_out_an_ack_after_the_shadow_read() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let reads = [
        (T0 + 180, read("00:03:10.000", "00:03:10.020")),
        (T0 + 240, read("00:04:08.000", "00:04:08.500")),
    ];
    let rep = with_intake(dir.path(), &reads, None)?;
    let pm = rep.alerts_by_kind.kinds.get("pm_message").copied();
    assert_eq!(pm.map(|c| c.poller_only), Some(1), "Z counted: {rep:?}");
    let text = parity::render(&rep);
    let z = format!(
        "  not a race: alerts poller-only {Z}@2023-11-15T00:03:05Z mcp:z: message arrived 2023-11-15T00:03:20Z; earliest ack or reply 2023-11-15T00:04:10Z, after the PM-intake read 2023-11-15T00:04:08.000Z-2023-11-15T00:04:08.500Z of the shadow cycle starting 2023-11-15T00:04:05Z, the first to read the queue after the arrival; that read saw no ack\n"
    );
    assert!(text.contains(&z), "{text}");
    assert!(
        text.contains(
            "listed, still counted (#11826): possible race 0, not a race 1, window edge 2\n"
        ),
        "{text}"
    );
    Ok(())
}

/// #13397 AC2: a scheduler-only `pm_message` acked (00:03:02) before the
/// logged intake read (00:03:10) of the shadow cycle that raised it: that
/// read saw the ack, so the ack race cannot explain it. Listed, counted.
/// Red on e471b9e0c1: the row was counted with no listed line.
#[test]
fn intake_record_rules_out_a_scheduler_only_row_acked_before_the_read() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let acks = dir.path().join("inbox/pm-acks.jsonl");
    fs::write(
        &acks,
        fs::read_to_string(&acks)? + &ack_row("00:03:02", "V1"),
    )?;
    let reads = [(T0 + 180, read("00:03:10.000", "00:03:10.020"))];
    let rep = with_intake(dir.path(), &reads, Some((T0 + 180, "mcp:v", "V1")))?;
    let pm = rep.alerts_by_kind.kinds.get("pm_message").copied();
    assert_eq!(pm.map(|c| c.scheduler_only), Some(1), "V1 counted: {rep:?}");
    let text = parity::render(&rep);
    let v = "  not a race: alerts scheduler-only V1@2023-11-15T00:03:00Z mcp:v: earliest ack or reply 2023-11-15T00:03:02Z, before the PM-intake read 2023-11-15T00:03:10.000Z-2023-11-15T00:03:10.020Z of the shadow cycle that raised it; that read saw the ack\n";
    assert!(text.contains(v), "{text}");
    Ok(())
}

/// #13397 fail-open: an intake record that does not parse is a missing
/// record, so `Z` falls back to the lap-log bound (#11826): a possible
/// race, listed and counted.
#[test]
fn intake_record_unreadable_keeps_the_row_listed_and_counted() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let bad = serde_json::json!({"ts": "x", "end": "2023-11-15T00:04:15Z"});
    let rep = with_intake(dir.path(), &[(T0 + 240, bad)], None)?;
    let pm = rep.alerts_by_kind.kinds.get("pm_message").copied();
    assert_eq!(pm.map(|c| c.poller_only), Some(1), "Z counted: {rep:?}");
    let text = parity::render(&rep);
    let z = format!("  possible race: alerts poller-only {Z}@2023-11-15T00:03:05Z mcp:z: ");
    assert!(text.contains(&z), "{text}");
    let span =
        "in the second of the PM-intake read 2023-11-15T00:04:09.490Z-2023-11-15T00:04:11.010Z";
    assert!(text.contains(span), "{text}");
    Ok(())
}

/// One boundary case of the poller-only intake rule for `Z` (arrived
/// 00:03:20, acked 00:04:10, read by the 00:04:05 cycle).
struct Boundary {
    name: &'static str,
    /// The 00:03:00 cycle's intake read, or none.
    prev: Option<(&'static str, &'static str)>,
    /// The 00:04:05 cycle's intake read.
    next: (&'static str, &'static str),
    /// The listed class `Z` must carry.
    class: &'static str,
    /// A fragment of its reason.
    why: &'static str,
}

/// #13397 critic round: pins each edge of `poller_verdict`. `Z` stays
/// counted and is listed in every case; none excludes it.
#[test]
fn intake_record_boundaries_keep_z_listed_and_counted() -> TestResult {
    let cases = [
        Boundary {
            name: "(a) ack in the read's start second",
            prev: Some(("00:03:10.000", "00:03:10.020")),
            next: ("00:04:10.400", "00:04:10.500"),
            class: "possible race",
            why: "earliest ack or reply 2023-11-15T00:04:10Z, in the second of the PM-intake read 2023-11-15T00:04:10.400Z-2023-11-15T00:04:10.500Z",
        },
        Boundary {
            name: "(b) ack in the second after the read's end",
            prev: Some(("00:03:10.000", "00:03:10.020")),
            next: ("00:04:09.000", "00:04:09.999"),
            class: "not a race",
            why: "after the PM-intake read 2023-11-15T00:04:09.000Z-2023-11-15T00:04:09.999Z",
        },
        Boundary {
            name: "(c) an intake read in the arrival's second",
            prev: Some(("00:03:20.300", "00:03:20.400")),
            next: ("00:04:15.000", "00:04:15.040"),
            class: "possible race",
            why: "in the second of the PM-intake read 2023-11-15T00:03:20.300Z-2023-11-15T00:03:20.400Z; which shadow cycle read it first is not logged",
        },
        Boundary {
            name: "(d) the cycle before has no intake and spans the arrival",
            prev: None,
            next: ("00:04:15.000", "00:04:15.040"),
            class: "possible race",
            why: "the intake second is not logged",
        },
        Boundary {
            name: "(e) an inverted record (ts after end)",
            prev: Some(("00:03:10.000", "00:03:10.020")),
            next: ("00:04:15.000", "00:04:14.000"),
            class: "possible race",
            why: "the intake second is not logged",
        },
    ];
    for c in cases {
        let dir = tempfile::tempdir()?;
        fixture(dir.path(), true)?;
        // #11826: the record's intake alone, no lap-log fallback.
        fs::remove_file(layout(dir.path()).shadow_dir().join("poll-phases.jsonl"))?;
        let mut reads = vec![(T0 + 240, read(c.next.0, c.next.1))];
        if let Some((ts, end)) = c.prev {
            reads.push((T0 + 180, read(ts, end)));
        }
        let rep = with_intake(dir.path(), &reads, None)?;
        let text = parity::render(&rep);
        let head = format!(
            "  {}: alerts poller-only {Z}@2023-11-15T00:03:05Z mcp:z: ",
            c.class
        );
        let line = text.lines().find(|l| l.starts_with(&head));
        assert!(
            line.is_some_and(|l| l.contains(c.why)),
            "{}: {line:?}\n{text}",
            c.name
        );
        let excluded = rep
            .ack_races
            .iter()
            .any(|r| r.row.fingerprint.as_deref() == Some(Z));
        assert!(!excluded, "{}: Z excluded\n{text}", c.name);
        let counted = rep
            .alerts_by_kind
            .unmatched
            .iter()
            .any(|u| u.fingerprint.as_deref() == Some(Z));
        assert!(counted, "{}: Z not counted\n{text}", c.name);
    }
    Ok(())
}
