//! #11826 Dfp ruling ("Exclude them") and #13234: parity leaves ack-raced
//! `pm_message` rows out of the alert and wake comparison, per row, with a
//! proof record. Synthetic sessions, ids and times only.

mod common;
mod sched_support;

use std::fs;
use std::path::Path;

use common::{SHADOW_LAPS_60_120, key, record, write_shadow_laps};
use sched_support::{T0, layout};
use trusty_architect::inbox::cursor::Inbox;
use trusty_architect::sched::cutover::Thresholds;
use trusty_architect::sched::parity;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const A: &str = "aaaaaaaaaaaa"; // raced: held by the live triage, acked +45 s
const N: &str = "nnnnnnnnnnnn"; // acked +20 s, but no held row: no evidence
const L: &str = "llllllllllll"; // held, but acked +500 s: no evidence
// #13234: live raised, arrived after its shadow window start, acked before
// the next shadow read. Its id is `sha1(P_MSG)[:12]`, checked by `messages`.
const P: &str = "74ad1434c1c9";
const P_MSG: &str =
    r#"{"ts": "2023-11-15T00:01:20Z", "session": "mcp:p", "kind": "decision", "text": "p"}"#;
const Q: &str = "qqqqqqqqqqqq"; // live raised, acked after the next shadow read
const R: &str = "rrrrrrrrrrrr"; // live raised, never acked
// #13234: non-MCP (`tm-a`), arrived and acked like P.
const T: &str = "7623c7e21791";
const T_MSG: &str =
    r#"{"ts": "2023-11-15T00:01:20Z", "session": "tm-a", "kind": "decision", "text": "t"}"#;
// #13234: MCP, acked like P, but arrived before its shadow window start.
const U: &str = "14738b67f9d7";
const U_MSG: &str =
    r#"{"ts": "2023-11-15T00:00:50Z", "session": "mcp:u", "kind": "decision", "text": "u"}"#;

/// Appends `lines` to `inbox/pm-messages.jsonl` and checks each id against
/// the inbox's own `sha1(line)[:12]` (#13234: the poller arm joins on it).
fn messages(dir: &Path, lines: &[(&str, &str)]) -> TestResult {
    let path = dir.join("inbox/pm-messages.jsonl");
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    for (line, _) in lines {
        text += &format!("{line}\n");
    }
    fs::write(&path, text)?;
    let inbox = Inbox {
        dir: dir.join("inbox"),
    };
    let ids: Vec<String> = inbox.messages().into_iter().map(|m| m.id).collect();
    for (_, id) in lines {
        assert!(ids.iter().any(|i| i == id), "{id} not in {ids:?}");
    }
    Ok(())
}

fn iso(hms: &str) -> String {
    format!("2023-11-15T{hms}Z")
}

fn alert_row(hms: &str, s: &str, k: &str, f: &str) -> String {
    format!(
        "{{\"ts\": \"{}\", \"session\": \"{s}\", \"pane\": \"\", \"kind\": \"{k}\", \"fingerprint\": \"{f}\"}}\n",
        iso(hms)
    )
}

fn held_row(hms: &str, s: &str, id: &str) -> String {
    format!(
        "{{\"ts\": \"{}\", \"id\": \"{id}\", \"kind\": \"pm_message\", \"session\": \"{s}\", \
         \"decision\": \"log\", \"path\": \"rule:pm_intake\", \
         \"reason\": \"mcp message already acked or replied\"}}\n",
        iso(hms)
    )
}

fn ack_row(hms: &str, id: &str) -> String {
    format!(
        "{{\"ts\": \"{}\", \"id\": \"{id}\", \"outcome\": \"o\"}}\n",
        iso(hms)
    )
}

/// Three shadow cycles at T0, T0+60, T0+120 (60 s windows). Cycle 0 raises
/// `ctx` (matched) and scheduler-only `pm_message` rows `A`, `N`, `L`, and
/// wakes for `ctx`, `A` and `N`. `poller` adds the live `pm_message` rows
/// `P`, `Q`, `R` at 00:01:30. `evidence` false writes no held, ack or reply
/// rows, so nothing may be excluded.
fn fixture(dir: &Path, evidence: bool, poller: bool) -> TestResult<parity::Report> {
    let l = layout(dir);
    fs::create_dir_all(dir.join("inbox"))?;
    let alerts = vec![
        key("tm-a", "ctx", "31"),
        key("mcp:a", "pm_message", A),
        key("mcp:n", "pm_message", N),
        key("mcp:l", "pm_message", L),
    ];
    let woken = vec![
        key("tm-a", "ctx", "31"),
        key("mcp:a", "pm_message", A),
        key("mcp:n", "pm_message", N),
    ];
    let mut log = String::new();
    for i in 0..3 {
        let r = if i == 0 {
            record(T0, alerts.clone(), woken.clone())
        } else {
            record(T0 + 60 * i, vec![], vec![])
        };
        log += &format!("{}\n", serde_json::to_string(&r)?);
    }
    fs::write(l.shadow_log(), log)?;
    let mut rows = alert_row("00:00:30", "tm-a", "ctx", "31");
    if poller {
        for (s, id) in [("mcp:p", P), ("mcp:q", Q), ("mcp:r", R)] {
            rows += &alert_row("00:01:30", s, "pm_message", id);
        }
    }
    fs::write(l.alerts(), rows)?;
    if poller {
        messages(dir, &[(P_MSG, P)])?;
    }
    // The live rule wake for ctx, keyed by its alert id.
    let id = parity::alert_id("tm-a", "ctx", "31", &iso("00:00:30"));
    let mut triage = format!(
        "{{\"ts\": \"{}\", \"id\": \"{id}\", \"kind\": \"ctx\", \"session\": \"tm-a\", \
         \"decision\": \"wake\", \"path\": \"rule:ctx\"}}\n",
        iso("00:00:30")
    );
    let (mut acks, mut replies) = (String::new(), String::new());
    if evidence {
        triage += &(held_row("00:00:30", "mcp:a", A) + &held_row("00:00:30", "mcp:l", L));
        acks = ack_row("00:00:50", A)
            + &ack_row("00:00:20", N)
            + &ack_row("00:08:20", L)
            + &ack_row("00:01:50", P)
            + &ack_row("00:02:30", Q);
        // A's earliest is the reply, 45 s after the cycle start.
        replies = ack_row("00:00:45", A);
    }
    fs::write(dir.join("inbox/triage.jsonl"), triage)?;
    fs::write(dir.join("inbox/pm-acks.jsonl"), acks)?;
    fs::write(dir.join("inbox/mcp-replies.jsonl"), replies)?;
    // #11826: the shadow's recorded PM-intake reads (lap log).
    write_shadow_laps(dir, &SHADOW_LAPS_60_120)?;
    Ok(parity::load(&l, T0)?)
}

/// The ack-race proof record of a `--by-kind` report: its header and the
/// indented row lines under it.
fn proof(rep: &parity::Report) -> String {
    let text = parity::render_by_kind(rep, &Thresholds::default(), Some(0));
    let mut lines = text
        .lines()
        .skip_while(|l| !l.starts_with("ack-raced proof record"));
    let head = lines.next().map(|l| format!("{l}\n")).unwrap_or_default();
    let rows: String = lines
        .take_while(|l| l.starts_with("  "))
        .map(|l| format!("{l}\n"))
        .collect();
    head + &rows
}

/// #11826 Dfp: a scheduler-only `pm_message` alert and wake the live triage
/// held as answered, whose earliest ack or reply came 0-120 s after the
/// shadow cycle start, leave the alert and wake comparison.
/// Red on 2576574357: the rows were counted, not excluded.
#[test]
fn dfp_excludes_ack_raced_rows_with_evidence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true, false)?;
    assert_eq!(rep.alerts.matched, 1, "{rep:?}");
    assert_eq!(
        rep.alerts.scheduler_only, 2,
        "A left out, N and L kept: {rep:?}"
    );
    assert_eq!(rep.wakes.matched, 1, "{rep:?}");
    assert_eq!(rep.wakes.scheduler_only, 1, "A left out, N kept: {rep:?}");
    assert_eq!(rep.alerts_identity.scheduler_only, 2, "{rep:?}");
    let pm = rep.alerts_by_kind.kinds.get("pm_message").copied();
    assert_eq!(pm.map(|c| c.scheduler_only), Some(2), "{rep:?}");
    let text = parity::render(&rep);
    assert!(
        text.contains(
            "pm_message ack-raced rows excluded (#11826 Dfp): alerts 1 (scheduler-only 1, poller-only 0), wakes 1 (scheduler-only 1, poller-only 0)\n"
        ),
        "{text}"
    );
    Ok(())
}

/// #11826 Dfp: with no held, ack or reply rows, nothing is excluded, by kind
/// alone or otherwise; a held row with a late ack, or an ack with no held
/// row, is not evidence either.
/// Red on 2576574357: the report had no excluded line.
#[test]
fn dfp_excludes_nothing_without_evidence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), false, true)?;
    assert_eq!(rep.alerts.scheduler_only, 3, "{rep:?}");
    assert_eq!(rep.alerts.poller_only, 3, "{rep:?}");
    assert_eq!(rep.wakes.scheduler_only, 2, "{rep:?}");
    let text = parity::render(&rep);
    assert!(
        text.contains("pm_message ack-raced rows excluded (#11826 Dfp): alerts 0 (scheduler-only 0, poller-only 0), wakes 0 (scheduler-only 0, poller-only 0)\n"),
        "{text}"
    );
    // With evidence, N (no held row) and L (late ack) still stay in.
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true, true)?;
    let record = proof(&rep);
    assert!(!record.contains(N) && !record.contains(L), "{record}");
    assert!(!record.contains(Q) && !record.contains(R), "{record}");
    Ok(())
}

/// #11826 Dfp: the excluded rows leave both sides of the percentage; the
/// matched numerator never held them, the thresholds and the verdict rule
/// stay at 120 cycles and 95%.
/// Red on 2576574357: alerts 1 of 4 (25.0%), wakes 1 of 3 (33.3%).
#[test]
fn dfp_exclusion_shrinks_the_denominator_only() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true, false)?;
    // Alerts: 1 matched of 1 + 2 kept scheduler-only; wakes: 1 of 1 + 1.
    assert!((rep.alert_pct() - 100.0 / 3.0).abs() < 1e-9, "{rep:?}");
    assert!((rep.wake_pct() - 50.0).abs() < 1e-9, "{rep:?}");
    let text = parity::render(&rep);
    assert!(
        text.contains("alert match: 33.3% (identity only 33.3%)\n"),
        "{text}"
    );
    assert!(text.contains("wake match: 50.0%"), "{text}");
    assert!(
        text.contains("verdict: FAIL (identity plus fallback; needs at least 120 cycles and 95.0% for alerts and for wakes)\n"),
        "{text}"
    );
    Ok(())
}

/// #11826 Dfp: every excluded row is in the proof record with its identity
/// (`id@at`), side, section and the evidence the rule matched.
/// Red on 2576574357: no proof record. Red on 614db4d287: the plain report
/// printed the count only.
#[test]
fn dfp_proof_record_lists_each_excluded_row_with_its_evidence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true, false)?;
    let record = proof(&rep);
    // #11826 Architect ruling (b): the scheduler-only arm saw the hold.
    let evidence = "aaaaaaaaaaaa@2023-11-15T00:00:00Z mcp:a: observed: live cycle starting 2023-11-15T00:00:30Z held it as answered; earliest ack or reply 2023-11-15T00:00:45Z, 45 s after the shadow cycle start";
    let want = format!(
        "ack-raced proof record (#11826 Dfp): 2 rows excluded\n  alerts scheduler-only {evidence}\n  wakes scheduler-only {evidence}\n"
    );
    assert_eq!(record, want);
    // #11826 follow-up A: without --by-kind the report lists every row too.
    let plain = parity::render(&rep);
    let row = format!("  alerts scheduler-only {evidence}\n");
    assert!(plain.contains(&row), "{plain}");
    Ok(())
}

/// #13234: a poller-only `pm_message` the live side raised and the ack then
/// answered before the shadow's next read is ack-raced. The evidence is the
/// shadow side's: the live triage never holds a row the live side raised.
/// `Q` (acked after the shadow's next read) and `R` (never acked) stay in.
/// Red on 2576574357: the poller-only arm read live held rows, so it was 0.
/// Red on 9186fc5eff: the line said `inferred` and timed the live row.
#[test]
fn poller_only_ack_race_reads_the_shadow_side() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true, true)?;
    assert_eq!(
        rep.alerts.poller_only, 2,
        "P left out, Q and R kept: {rep:?}"
    );
    let record = proof(&rep);
    // #11826: the ack predates the recorded PM-intake read (lap log) of
    // the first ok shadow cycle after the message arrived.
    let line = "  alerts poller-only 74ad1434c1c9@2023-11-15T00:01:30Z mcp:p: proven: message arrived 2023-11-15T00:01:20Z; earliest ack or reply 2023-11-15T00:01:50Z, before the PM-intake read 2023-11-15T00:02:03.990Z-2023-11-15T00:02:09.010Z of the shadow cycle starting 2023-11-15T00:02:00Z, the first to read the queue after the arrival, so that read held it as answered\n";
    assert!(record.contains(line), "{record}");
    for l in record.lines().filter(|l| l.contains(" poller-only ")) {
        assert!(l.contains(": proven: ") && !l.contains("observed"), "{l}");
    }
    let head = "ack-raced proof record (#11826 Dfp): 3 rows excluded\n";
    assert!(record.starts_with(head), "{record}");
    Ok(())
}

/// #13234: the shadow intake holds only an MCP message as answered, so a
/// poller-only non-MCP `pm_message` (session `tm-a`) acked before the next
/// shadow read, with the same times as `P`, is not ack-raced: it stays in
/// the counts and out of the proof record.
/// Red on dd8475e17b: the poller-only arm never checked the session, so `T`
/// was excluded like `P` (poller-only 2, 4 rows in the record).
#[test]
fn poller_only_non_mcp_acked_row_stays_in_the_counts() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true, true)?;
    let l = layout(dir.path());
    let alerts = fs::read_to_string(l.alerts())? + &alert_row("00:01:30", "tm-a", "pm_message", T);
    fs::write(l.alerts(), alerts)?;
    let acks_path = dir.path().join("inbox/pm-acks.jsonl");
    let acks = fs::read_to_string(&acks_path)? + &ack_row("00:01:50", T);
    fs::write(&acks_path, acks)?;
    // #13234: T arrived after its window start, so only the session keeps it.
    messages(dir.path(), &[(T_MSG, T)])?;
    let rep = parity::load(&l, T0)?;
    assert_eq!(
        rep.alerts.poller_only, 3,
        "P left out, Q, R and T kept: {rep:?}"
    );
    let record = proof(&rep);
    assert!(!record.contains(T), "{record}");
    let head = "ack-raced proof record (#11826 Dfp): 3 rows excluded\n";
    assert!(record.starts_with(head), "{record}");
    Ok(())
}

/// #13234: the shadow reads each queue line once. A poller-only MCP
/// `pm_message` (`U`) that arrived at 00:00:50, before the 00:01:00 start of
/// the shadow window holding its 00:01:30 live row, was read by an earlier
/// shadow cycle that did not raise it, so the ack at 00:01:50 explains
/// nothing: it stays in the counts and out of the proof record.
/// Red on dd8475e17b and c68b4f71bd: the poller-only arm checked the ack
/// against the next shadow cycle only (and, on c68b4f71bd, the `mcp:*`
/// session, which `U` has), so `U` was excluded like `P`.
#[test]
fn poller_only_row_that_arrived_before_its_shadow_window_stays_in() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true, true)?;
    let l = layout(dir.path());
    let alerts = fs::read_to_string(l.alerts())? + &alert_row("00:01:30", "mcp:u", "pm_message", U);
    fs::write(l.alerts(), alerts)?;
    let acks_path = dir.path().join("inbox/pm-acks.jsonl");
    let acks = fs::read_to_string(&acks_path)? + &ack_row("00:01:50", U);
    fs::write(&acks_path, acks)?;
    messages(dir.path(), &[(U_MSG, U)])?;
    let rep = parity::load(&l, T0)?;
    assert_eq!(
        rep.alerts.poller_only, 3,
        "P left out, Q, R and U kept: {rep:?}"
    );
    let record = proof(&rep);
    assert!(!record.contains(U), "{record}");
    assert!(record.contains(P), "{record}");
    let head = "ack-raced proof record (#11826 Dfp): 3 rows excluded\n";
    assert!(record.starts_with(head), "{record}");
    Ok(())
}
