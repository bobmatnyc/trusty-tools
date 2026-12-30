//! Unit tests for [`super`] — the per-turn ledger (#12897).

use super::*;
use crate::core::turn_ledger_read::{list_turns, list_turns_with, render_turns};

/// One assistant transcript line in Claude Code's shape.
fn assistant(id: &str, stop: &str, input: u64, output: u64) -> String {
    let stop = if stop == "null" {
        "null".to_string()
    } else {
        format!("\"{stop}\"")
    };
    format!(
        r#"{{"type":"assistant","isSidechain":false,"message":{{"id":"{id}","role":"assistant","stop_reason":{stop},"usage":{{"input_tokens":{input},"cache_creation_input_tokens":3,"cache_read_input_tokens":10,"output_tokens":{output}}}}}}}"#
    )
}

const TOOL_RESULT: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t-1","type":"tool_result","content":"ok"}]},"toolUseResult":{"stdout":"ok"}}"#;
const META: &str =
    r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"Caveat: local commands"}}"#;
const SHELL: &str =
    r#"{"type":"user","message":{"role":"user","content":"<bash-stdout>done</bash-stdout>"}}"#;
const PROMPT: &str =
    r#"{"type":"user","message":{"role":"user","content":"please fix the build"}}"#;

/// A Claude config dir holding a transcript; returns (config dir, transcript).
fn config_with_transcript() -> (tempfile::TempDir, PathBuf) {
    let cfg = tempfile::tempdir().expect("config dir");
    let dir = cfg.path().join("projects").join("p");
    std::fs::create_dir_all(&dir).expect("mkdir projects");
    let path = dir.join("s1.jsonl");
    std::fs::write(&path, "").expect("create transcript");
    (cfg, path)
}

fn append(path: &Path, lines: &[&str]) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open transcript");
    for line in lines {
        writeln!(f, "{line}").expect("append line");
    }
}

/// Run one PM turn: prompt at the current transcript end, `lines`, then Stop.
fn pm_turn(root: &Path, cfg: &Path, transcript: &Path, lines: &[&str]) -> TurnOutcome {
    let raw = transcript.to_str().expect("utf-8 path");
    let offset = prompt_offset(Some(cfg), Some(raw));
    begin_turn(root, "s1", offset, Some("zz-T00@0101".into())).expect("begin turn");
    append(transcript, lines);
    record_pm_stop(root, Some(cfg), "s1", Some(raw)).expect("a PM row")
}

/// Criterion 1: three tool calls, output summed per message id. #14808: these
/// lines carry no `requestId`, so each message is its own row, and the rows
/// sum to the turn total the single row held before.
#[test]
fn a_pm_turn_with_three_tool_calls_writes_one_row_per_message_summing_to_the_turn() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    // An earlier turn the offset must exclude.
    append(
        &transcript,
        &[PROMPT, assistant("m-0", "end_turn", 1, 1000).as_str()],
    );
    let (a1, a2, a3) = (
        assistant("m-1", "tool_use", 2, 5),
        assistant("m-2", "tool_use", 2, 7),
        assistant("m-3", "tool_use", 2, 11),
    );
    let fin = assistant("m-4", "end_turn", 2, 13);
    let lines: [&str; 12] = [
        PROMPT,
        &a1,
        &a1,
        TOOL_RESULT,
        &a2,
        &a2,
        TOOL_RESULT,
        &a3,
        &a3,
        &a3,
        TOOL_RESULT,
        &fin,
    ];
    let outcome = pm_turn(root.path(), cfg.path(), &transcript, &lines);
    assert!(outcome.written(), "{outcome:?}");
    let listing = list_turns(root.path(), None, 0);
    assert_eq!(listing.rows.len(), 4, "one row per message: {listing:?}");
    assert_eq!(
        listing.rows, outcome.records,
        "the rows on disk are the rows built"
    );
    let total = summed(&listing.rows);
    assert_eq!(total.output_tokens, 5 + 7 + 11 + 13, "per id, not per line");
    assert_eq!(total.input_tokens, 8);
    assert_eq!(total.cache_read_input_tokens, 40);
    assert_eq!(total, outcome.record.tokens, "rows sum to the turn total");
    let ids: Vec<_> = listing
        .rows
        .iter()
        .map(|r| r.message_id.as_deref())
        .collect();
    assert_eq!(ids, [Some("m-1"), Some("m-2"), Some("m-3"), Some("m-4")]);
    for row in &listing.rows {
        assert_eq!(row.turn, 1);
        assert_eq!(row.kind, TurnKind::Pm);
        assert_eq!(row.task.as_deref(), Some("zz-T00@0101"));
        assert!(!row.incomplete && !row.truncated && row.error.is_none());
        assert_eq!(
            row.gap,
            [GAP_ATTEMPT_IDS_NOT_EXPOSED, GAP_REQUEST_ID_MISSING]
        );
    }
}

/// The token sums of `rows`, as a per-turn reader adds them up.
fn summed(rows: &[TurnRecord]) -> TurnTokens {
    rows.iter().fold(TurnTokens::default(), |mut sum, row| {
        sum.input_tokens += row.tokens.input_tokens;
        sum.cache_creation_input_tokens += row.tokens.cache_creation_input_tokens;
        sum.cache_read_input_tokens += row.tokens.cache_read_input_tokens;
        sum.output_tokens += row.tokens.output_tokens;
        sum
    })
}

/// Criterion 2: tool-result, meta and shell-output lines neither split the
/// turn nor change its number.
#[test]
fn tool_result_meta_and_shell_lines_do_not_split_a_turn() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let (a1, fin) = (
        assistant("m-1", "tool_use", 1, 4),
        assistant("m-2", "end_turn", 1, 6),
    );
    let outcome = pm_turn(
        root.path(),
        cfg.path(),
        &transcript,
        &[PROMPT, a1.as_str(), TOOL_RESULT, META, SHELL, fin.as_str()],
    );
    assert_eq!(outcome.record.turn, 1);
    assert_eq!(outcome.record.tokens.output_tokens, 10);
    let next = pm_turn(
        root.path(),
        cfg.path(),
        &transcript,
        &[PROMPT, fin.as_str()],
    );
    assert_eq!(
        next.record.turn, 2,
        "the meta and shell lines started no turn"
    );
    // #14808: rows are per request now; the turns they name are still 1 and 2.
    let mut turns: Vec<u64> = list_turns(root.path(), Some("s1"), 0)
        .rows
        .iter()
        .map(|r| r.turn)
        .collect();
    turns.dedup();
    assert_eq!(turns, [1, 2]);
}

/// A last assistant line that is not `end_turn` still writes, marked incomplete.
#[test]
fn an_unfinished_last_message_marks_the_row_incomplete() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let a1 = assistant("m-1", "tool_use", 1, 4);
    let outcome = pm_turn(root.path(), cfg.path(), &transcript, &[PROMPT, a1.as_str()]);
    assert!(outcome.written());
    assert!(outcome.record.incomplete);
}

/// Criteria 4 and the fail-open rule: an unwritable turns directory is
/// reported as not written, and the call returns normally.
#[test]
fn an_unwritable_turns_dir_reports_the_row_as_not_written() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    std::fs::create_dir_all(root.path().join("usage")).expect("mkdir usage");
    std::fs::write(turns_dir_in(root.path()), "not a directory").expect("blocker");
    let fin = assistant("m-1", "end_turn", 1, 4);
    let outcome = pm_turn(
        root.path(),
        cfg.path(),
        &transcript,
        &[PROMPT, fin.as_str()],
    );
    assert!(matches!(outcome.stored, Stored::Failed(_)), "{outcome:?}");
    assert!(!outcome.written());
}

/// Criterion 5: a day at its cap returns day-full, the row is not written,
/// and the reader flags the day undercounted.
#[test]
fn a_full_day_is_not_written_and_reads_as_undercounted() {
    let root = tempfile::tempdir().expect("root");
    let dir = turns_dir_in(root.path());
    let mut row = TurnRecord::new("s1", 1, TurnKind::Pm);
    row.ts = "2026-12-07T10:00:00Z".into();
    assert_eq!(append_turn_bounded(&dir, &row, 10, 14), Stored::Written);
    row.turn = 2;
    assert_eq!(append_turn_bounded(&dir, &row, 10, 14), Stored::DayFull);
    row.turn = 3;
    assert_eq!(append_turn_bounded(&dir, &row, 10, 14), Stored::DayFull);
    let listing = list_turns(root.path(), None, 0);
    assert_eq!(listing.rows.len(), 1, "only the written row: {listing:?}");
    assert_eq!(listing.undercounted_days, vec!["2026-12-07".to_string()]);
    assert_eq!(
        listing.skipped_lines, 0,
        "the day_full sentinel is not malformed"
    );
    assert!(render_turns(&listing).contains("UNDERCOUNTED 2026-12-07"));
}

/// Criterion 6: a PM transcript outside the config dir is never read.
#[test]
fn a_pm_transcript_outside_the_config_dir_is_never_read() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, _) = config_with_transcript();
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let outside = elsewhere.path().join("s1.jsonl");
    std::fs::write(
        &outside,
        format!("{}\n", assistant("m-1", "end_turn", 1, 99)),
    )
    .expect("w");
    let raw = outside.to_str().expect("utf-8");
    begin_turn(root.path(), "s1", 0, None).expect("begin");
    let outcome = record_pm_stop(root.path(), Some(cfg.path()), "s1", Some(raw)).expect("row");
    assert!(outcome.written());
    assert_eq!(outcome.record.tokens, TurnTokens::default());
    assert_eq!(
        outcome.record.error.as_deref(),
        Some(ERROR_TRANSCRIPT_REFUSED)
    );
}

/// Criterion 6: an agent transcript outside the config dir is never read.
#[test]
fn an_agent_transcript_outside_the_config_dir_is_never_read() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, _) = config_with_transcript();
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let outside = elsewhere.path().join("agent-a1.jsonl");
    std::fs::write(
        &outside,
        format!("{}\n", assistant("m-1", "end_turn", 1, 99)),
    )
    .expect("w");
    begin_turn(root.path(), "s1", 0, None).expect("begin");
    let raw = outside.to_str().expect("utf-8");
    let outcome = record_agent_stop(
        root.path(),
        Some(cfg.path()),
        "s1",
        Some("a1"),
        None,
        Some(raw),
    )
    .expect("row");
    assert!(outcome.written());
    assert_eq!(outcome.record.tokens.output_tokens, 0);
    assert_eq!(
        outcome.record.error.as_deref(),
        Some(ERROR_TRANSCRIPT_REFUSED)
    );
    assert_eq!(outcome.record.kind, TurnKind::Agent);
    assert_eq!(
        outcome.record.task, None,
        "a missing binding is a null task"
    );
}

/// An agent continued after its first unblocked stop gets one row per stop,
/// each holding only the tokens added since its previous row (#12897 review).
#[test]
fn an_agent_that_stops_twice_gets_one_incremental_row_per_stop() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, _) = config_with_transcript();
    let dir = cfg
        .path()
        .join("projects")
        .join("p")
        .join("s1")
        .join("subagents");
    std::fs::create_dir_all(&dir).expect("mkdir subagents");
    let agent = dir.join("agent-a1.jsonl");
    std::fs::write(&agent, "").expect("create agent transcript");
    let raw = agent.to_str().expect("utf-8 path");
    begin_turn(root.path(), "s1", 0, None).expect("begin");
    let stop = || {
        record_agent_stop(
            root.path(),
            Some(cfg.path()),
            "s1",
            Some("a1"),
            None,
            Some(raw),
        )
        .expect("an agent row")
    };
    let first_run = assistant("m-1", "end_turn", 1, 3);
    append(&agent, &[first_run.as_str()]);
    let first = stop();
    assert!(first.written(), "{first:?}");
    assert_eq!(
        first.record.tokens.output_tokens, 3,
        "a first stop folds from 0"
    );
    let second_run = assistant("m-2", "end_turn", 1, 4);
    append(&agent, &[PROMPT, second_run.as_str()]);
    let second = stop();
    assert!(second.written(), "{second:?}");
    assert_eq!(
        second.record.tokens.output_tokens, 4,
        "only the new run, not 3 + 4"
    );
    assert!(!second.record.truncated);
    let rows = list_turns(root.path(), Some("s1"), 0).rows;
    let summed: u64 = rows.iter().map(|r| r.tokens.output_tokens).sum();
    let whole = fold_turn(&agent, 0, false).expect("fold");
    assert_eq!(
        summed, whole.tokens.output_tokens,
        "rows sum to the transcript"
    );
    // A rewritten transcript, shorter than the stored offset, folds from 0.
    std::fs::write(&agent, format!("{}\n", assistant("m-9", "end_turn", 1, 2))).expect("rewrite");
    let third = stop();
    assert!(third.record.truncated, "an offset past EOF");
    assert_eq!(third.record.tokens.output_tokens, 2);
}

/// Criterion 8: n then n + 1 in one session; a new session id starts at 1.
#[test]
fn two_prompts_number_n_and_n_plus_one_and_a_new_session_starts_at_one() {
    let root = tempfile::tempdir().expect("root");
    let first = begin_turn(root.path(), "s1", 0, None).expect("first");
    let second = begin_turn(root.path(), "s1", 0, None).expect("second");
    let other = begin_turn(root.path(), "s2", 0, None).expect("other");
    assert_eq!((first.turn, second.turn, other.turn), (1, 2, 1));
    assert_eq!(prompt_offset(None, Some("/nowhere/s1.jsonl")), 0);
}

/// A state writer that always fails, as a full disk would.
fn failing_write(_: &Path, _: &str, _: &TurnState) -> std::io::Result<()> {
    Err(std::io::Error::other("injected state write failure"))
}

/// Review MEDIUM case 1: turn 1 is interrupted (no `Stop`), the prompt for
/// turn 2 fails to store its state, then `Stop` fires: no second turn-1 row.
#[test]
fn an_interrupted_turn_is_not_recorded_again_after_a_failed_prompt_write() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let raw = transcript.to_str().expect("utf-8");
    let offset = prompt_offset(Some(cfg.path()), Some(raw));
    assert_eq!(
        begin_turn(root.path(), "s1", offset, None)
            .expect("t1")
            .turn,
        1
    );
    let interrupted = assistant("m-1", "tool_use", 1, 4);
    append(&transcript, &[PROMPT, interrupted.as_str()]);
    let offset = prompt_offset(Some(cfg.path()), Some(raw));
    assert!(begin_turn_with(root.path(), "s1", offset, None, failing_write).is_err());
    let fin = assistant("m-2", "end_turn", 1, 6);
    append(&transcript, &[PROMPT, fin.as_str()]);
    assert!(
        record_pm_stop(root.path(), Some(cfg.path()), "s1", Some(raw)).is_none(),
        "no second row for turn 1"
    );
    assert!(list_turns(root.path(), None, 0).rows.is_empty());
    let next = begin_turn(root.path(), "s1", 0, None).expect("next prompt");
    assert_eq!(next.turn, 2, "numbering continues; no row ever carried 2");
}

/// Review MEDIUM case 2: the write marking turn 1 stopped fails, then a second
/// `Stop` fires: still one row for turn 1, and the next prompt is turn 2.
#[test]
fn a_failed_stop_mark_never_records_the_turn_twice() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let raw = transcript.to_str().expect("utf-8");
    begin_turn(root.path(), "s1", 0, None).expect("t1");
    let fin = assistant("m-1", "end_turn", 1, 4);
    append(&transcript, &[PROMPT, fin.as_str()]);
    let first = record_pm_stop_with(
        root.path(),
        Some(cfg.path()),
        "s1",
        Some(raw),
        failing_write,
    )
    .expect("a row");
    assert!(first.written(), "{first:?}");
    assert_eq!(first.record.turn, 1);
    assert!(
        record_pm_stop(root.path(), Some(cfg.path()), "s1", Some(raw)).is_none(),
        "the second Stop writes no row"
    );
    assert_eq!(list_turns(root.path(), None, 0).rows.len(), 1);
    let next = begin_turn(root.path(), "s1", 0, None).expect("next prompt");
    assert_eq!(next.turn, 2);
}

/// An unreadable transcript (a directory at the path) still writes a row, with
/// zero tokens and the unreadable marker.
#[test]
fn an_unreadable_transcript_writes_a_zero_token_row_marked_unreadable() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, _) = config_with_transcript();
    let dir = cfg.path().join("projects").join("p").join("s1-dir.jsonl");
    std::fs::create_dir_all(&dir).expect("a directory at the path");
    let raw = dir.to_str().expect("utf-8");
    begin_turn(root.path(), "s1", 0, None).expect("begin");
    let outcome = record_pm_stop(root.path(), Some(cfg.path()), "s1", Some(raw)).expect("row");
    assert!(outcome.written(), "{outcome:?}");
    assert_eq!(outcome.record.tokens, TurnTokens::default());
    assert_eq!(
        outcome.record.error.as_deref(),
        Some(ERROR_TRANSCRIPT_UNREADABLE)
    );
}

/// A malformed transcript line is skipped and the rest of the fold counts.
#[test]
fn a_malformed_transcript_line_is_skipped_and_the_rest_counts() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let (a1, fin) = (
        assistant("m-1", "tool_use", 1, 4),
        assistant("m-2", "end_turn", 1, 6),
    );
    let broken = r#"{"type":"assistant","message":{"id":"m-x","usage":{"output_tokens":"#;
    let outcome = pm_turn(
        root.path(),
        cfg.path(),
        &transcript,
        &[PROMPT, a1.as_str(), broken, "not json", fin.as_str()],
    );
    assert!(outcome.written(), "{outcome:?}");
    assert_eq!(
        outcome.record.tokens.output_tokens, 10,
        "4 + 6, broken line skipped"
    );
    assert!(outcome.record.error.is_none() && !outcome.record.incomplete);
}

/// Criterion 8: a failed state write is reported, and the Stop after it
/// records turn 0 with an error rather than the previous number.
#[test]
fn a_failed_state_write_never_reuses_the_previous_number() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let fin = assistant("m-1", "end_turn", 1, 4);
    let first = pm_turn(
        root.path(),
        cfg.path(),
        &transcript,
        &[PROMPT, fin.as_str()],
    );
    assert_eq!(first.record.turn, 1);
    // The write arm, on the root under test: the prompt's write fails loudly.
    assert!(begin_turn_with(root.path(), "s1", 0, None, failing_write).is_err());
    // What a failed write leaves: the consumed state of turn 1.
    let fin2 = assistant("m-2", "end_turn", 1, 6);
    append(&transcript, &[PROMPT, fin2.as_str()]);
    let raw = transcript.to_str().expect("utf-8");
    let second = record_pm_stop(root.path(), Some(cfg.path()), "s1", Some(raw)).expect("row");
    assert_eq!(second.record.turn, 0, "never turn 1 again");
    assert_eq!(second.record.error.as_deref(), Some(ERROR_NO_TURN_STATE));
    assert_eq!(
        second.record.tokens.output_tokens, 6,
        "only the new stretch"
    );
    assert_eq!(second.record.task, None);
}

/// Criterion 9: a written record reads back equal, including a null task.
#[test]
fn a_record_round_trips_through_the_reader_with_a_null_task() {
    let root = tempfile::tempdir().expect("root");
    let mut pm = TurnRecord::new("s1", 4, TurnKind::Pm);
    pm.tokens = TurnTokens {
        input_tokens: 1,
        cache_creation_input_tokens: 2,
        cache_read_input_tokens: 3,
        output_tokens: 4,
    };
    pm.incomplete = true;
    let mut agent = TurnRecord::new("s1", 4, TurnKind::Agent);
    agent.agent_id = Some("a1".into());
    agent.task = Some("zz-T00@0101".into());
    agent.error = Some(ERROR_TRANSCRIPT_UNREADABLE.into());
    let dir = turns_dir_in(root.path());
    for row in [&pm, &agent] {
        assert_eq!(
            append_turn_bounded(&dir, row, TURNS_DAY_CAP_BYTES, TURNS_KEEP_DAYS),
            Stored::Written
        );
    }
    let text = std::fs::read_to_string(dir.join(format!("{}.jsonl", &pm.ts[..10]))).expect("r");
    assert!(text.contains("\"task\":null"), "{text}");
    let listing = list_turns(root.path(), Some("s1"), 0);
    assert_eq!(listing.rows, vec![pm, agent]);
    assert_eq!(
        list_turns(root.path(), Some("s1"), 1).rows.len(),
        1,
        "limit"
    );
    assert!(
        list_turns(root.path(), Some("s9"), 0).rows.is_empty(),
        "session filter"
    );
}

/// Criterion 10: a malformed line is skipped and the listing goes on.
#[test]
fn a_malformed_ledger_line_is_skipped_by_the_reader() {
    let root = tempfile::tempdir().expect("root");
    let dir = turns_dir_in(root.path());
    std::fs::create_dir_all(&dir).expect("mkdir");
    let mut row = TurnRecord::new("s1", 1, TurnKind::Pm);
    row.ts = "2026-12-07T10:00:00Z".into();
    let good = serde_json::to_string(&row).expect("json");
    let body = format!("{good}\nnot json\n{{\"ts\":\"x\"}}\n{good}\n");
    std::fs::write(dir.join("2026-12-07.jsonl"), body).expect("write");
    let listing = list_turns(root.path(), None, 0);
    assert_eq!(listing.rows.len(), 2);
    assert_eq!(listing.skipped_lines, 2);
    assert!(render_turns(&listing).contains("skipped 2 malformed line(s)"));
}

/// A turn larger than the cap is folded from its tail and marked truncated.
#[test]
fn a_turn_larger_than_the_cap_is_marked_truncated() {
    let (_cfg, transcript) = config_with_transcript();
    let (a1, a2) = (
        assistant("m-1", "tool_use", 1, 4),
        assistant("m-2", "end_turn", 1, 6),
    );
    append(&transcript, &[a1.as_str(), a2.as_str()]);
    let whole = fold_turn_capped(&transcript, 0, u64::MAX, true).expect("fold");
    assert!(!whole.truncated);
    assert_eq!(whole.tokens.output_tokens, 10);
    let cap = a2.len() as u64 + 10;
    let tail = fold_turn_capped(&transcript, 0, cap, true).expect("fold");
    assert!(tail.truncated);
    assert_eq!(
        tail.tokens.output_tokens, 6,
        "only the whole line in the window"
    );
    let rewritten = fold_turn_capped(&transcript, u64::MAX, u64::MAX, true).expect("fold");
    assert!(rewritten.truncated, "an offset past EOF");
}

#[test]
fn a_stamp_yields_its_task_id() {
    assert_eq!(task_from_stamp("Task: zz-T00@0101"), "zz-T00@0101");
    assert_eq!(task_from_stamp("zz-T00"), "zz-T00");
}

/// The archive fixture: a real Claude Code transcript shape with `requestId`
/// `r-1` on two lines of message `m-1` and `r-2` on message `m-2`.
const TWO_REQUEST_TRANSCRIPT: &str = include_str!("archive/testdata/transcript.jsonl");

/// One assistant line carrying a `requestId`, `timestamp` and `model`.
fn requested(id: &str, request: &str, stop: &str, output: u64) -> String {
    format!(
        r#"{{"type":"assistant","isSidechain":false,"requestId":"{request}","timestamp":"2026-12-03T10:00:00.000Z","message":{{"id":"{id}","model":"claude-opus-5-5","role":"assistant","stop_reason":"{stop}","usage":{{"input_tokens":1,"output_tokens":{output}}}}}}}"#
    )
}

/// #14808: a turn of two model requests writes two rows, one per `requestId`,
/// each with its message id, model and timestamp, and their tokens sum to the
/// turn total the fold computes.
#[test]
fn a_two_request_turn_writes_one_row_per_request() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let lines: Vec<&str> = TWO_REQUEST_TRANSCRIPT.lines().collect();
    let outcome = pm_turn(root.path(), cfg.path(), &transcript, &lines);
    assert!(outcome.written(), "{outcome:?}");
    let listing = list_turns(root.path(), None, 0);
    let requests: Vec<_> = listing
        .rows
        .iter()
        .map(|r| r.request_id.as_deref())
        .collect();
    assert_eq!(requests, [Some("r-1"), Some("r-2")], "{listing:?}");
    let messages: Vec<_> = listing
        .rows
        .iter()
        .map(|r| r.message_id.as_deref())
        .collect();
    assert_eq!(messages, [Some("m-1"), Some("m-2")]);
    let times: Vec<_> = listing
        .rows
        .iter()
        .map(|r| r.request_ts.as_deref())
        .collect();
    assert_eq!(
        times,
        [
            Some("2026-12-03T10:00:02.000Z"),
            Some("2026-12-03T10:00:05.000Z")
        ],
        "the request's first counted line"
    );
    for row in &listing.rows {
        assert_eq!(row.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(row.gap, [GAP_ATTEMPT_IDS_NOT_EXPOSED]);
        assert_eq!((row.turn, row.task.as_deref()), (1, Some("zz-T00@0101")));
        assert_eq!(
            row.tokens.output_tokens, 1,
            "m-1 counted once over two lines"
        );
    }
    let whole = fold_turn(&transcript, 0, true).expect("fold");
    assert_eq!(
        summed(&listing.rows),
        whole.tokens,
        "per-turn total unchanged"
    );
    assert_eq!(summed(&listing.rows), outcome.record.tokens);
    assert!(render_turns(&listing).contains("req=r-1 model=claude-opus-5-5"));
}

/// #14808 fail-open: a line without `requestId` is never merged into another
/// request's row; it gets its own row with the `request_id_missing` gap.
#[test]
fn a_line_without_a_request_id_gets_its_own_row_marked_missing() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let (first, last) = (
        requested("m-1", "r-1", "tool_use", 2),
        requested("m-4", "r-2", "end_turn", 5),
    );
    let (bare_a, bare_b) = (
        assistant("m-2", "tool_use", 1, 3),
        assistant("m-3", "tool_use", 1, 4),
    );
    let lines: [&str; 6] = [PROMPT, &first, &bare_a, TOOL_RESULT, &bare_b, &last];
    let outcome = pm_turn(root.path(), cfg.path(), &transcript, &lines);
    assert!(outcome.written(), "{outcome:?}");
    let rows = list_turns(root.path(), None, 0).rows;
    let shape: Vec<(Option<&str>, u64)> = rows
        .iter()
        .map(|r| (r.request_id.as_deref(), r.tokens.output_tokens))
        .collect();
    let expected: [(Option<&str>, u64); 4] =
        [(Some("r-1"), 2), (None, 3), (None, 4), (Some("r-2"), 5)];
    assert_eq!(shape, expected);
    for row in &rows {
        let missing = row.gap.iter().any(|g| g == GAP_REQUEST_ID_MISSING);
        assert_eq!(missing, row.request_id.is_none(), "{row:?}");
        assert!(row.gap.iter().any(|g| g == GAP_ATTEMPT_IDS_NOT_EXPOSED));
    }
    assert_eq!(rows[1].message_id.as_deref(), Some("m-2"));
    let flagged: Vec<_> = rows.iter().map(|r| (r.truncated, r.incomplete)).collect();
    assert_eq!(flagged, [(false, false); 4], "a finished turn flags no row");
}

/// #14808: dedup stays on `message.id`; a request whose lines carry two
/// message ids is one row summing both, named by the first id; a repeated
/// message line under another `requestId` is not counted again.
#[test]
fn a_request_with_two_message_ids_is_one_row_summing_both() {
    let (_cfg, transcript) = config_with_transcript();
    let (a, b) = (
        requested("m-1", "r-1", "tool_use", 5),
        requested("m-2", "r-1", "end_turn", 7),
    );
    let repeat = requested("m-1", "r-9", "tool_use", 5);
    append(&transcript, &[a.as_str(), repeat.as_str(), b.as_str()]);
    let fold = fold_turn(&transcript, 0, true).expect("fold");
    assert_eq!(fold.requests.len(), 1, "{fold:?}");
    let request = &fold.requests[0];
    assert_eq!(request.request_id.as_deref(), Some("r-1"));
    assert_eq!(request.message_id.as_deref(), Some("m-1"));
    assert_eq!(request.tokens.output_tokens, 12);
    assert_eq!(fold.tokens, request.tokens, "the turn total is unchanged");
    assert_eq!(fold.messages, 2);
}

/// #14808: every row the hook path writes carries the attempt gap and no
/// attempt id key, the zero-token error row included.
#[test]
fn every_hook_row_carries_the_attempt_gap() {
    let root = tempfile::tempdir().expect("root");
    begin_turn(root.path(), "s1", 0, None).expect("begin");
    let outcome = record_pm_stop(root.path(), None, "s1", Some("/x.jsonl")).expect("row");
    assert!(outcome.written(), "{outcome:?}");
    assert_eq!(outcome.records.len(), 1, "an error turn is one zero row");
    let row = &outcome.records[0];
    assert_eq!(row.error.as_deref(), Some(ERROR_TRANSCRIPT_REFUSED));
    assert_eq!(row.gap, [GAP_ATTEMPT_IDS_NOT_EXPOSED]);
    assert_eq!(
        (row.request_id.as_deref(), row.tokens),
        (None, TurnTokens::default())
    );
    let dir = turns_dir_in(root.path());
    let text = std::fs::read_to_string(dir.join(format!("{}.jsonl", &row.ts[..10]))).expect("r");
    assert!(
        text.contains(r#""gap":["attempt_ids_not_exposed"]"#),
        "{text}"
    );
    for key in [r#""attempt_id""#, r#""response_attempt_id""#] {
        assert!(!text.contains(key), "no invented id: {text}");
    }
}

/// #14808: a row written before the request fields parses with them empty and
/// re-serializes byte-equal, so `tm turns --json` still matches the raw line.
#[test]
fn an_old_row_without_request_fields_parses_and_reserializes_unchanged() {
    let old = r#"{"ts":"2026-12-07T10:00:00Z","session_id":"s1","turn":3,"kind":"agent","agent_id":"a1","task":"zz-T00@0101","input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4,"truncated":false,"incomplete":true,"error":null}"#;
    let row: TurnRecord = serde_json::from_str(old).expect("an old row parses");
    assert_eq!(row.tokens.output_tokens, 4);
    assert!(row.request_id.is_none() && row.model.is_none() && row.message_id.is_none());
    assert!(row.request_ts.is_none() && row.gap.is_empty());
    assert_eq!(serde_json::to_string(&row).expect("json"), old);
}

/// #14808: a day at its cap drops every row of a turn, never part of one.
#[test]
fn a_full_day_drops_every_row_of_a_turn() {
    let root = tempfile::tempdir().expect("root");
    let dir = turns_dir_in(root.path());
    let mut first = TurnRecord::new("s1", 1, TurnKind::Pm);
    first.ts = "2026-12-07T10:00:00Z".into();
    first.request_id = Some("r-1".into());
    let mut second = first.clone();
    second.request_id = Some("r-2".into());
    let turn = [first, second];
    assert_eq!(append_turns_bounded(&dir, &turn, 10, 14), Stored::Written);
    let mut next = turn.clone();
    for row in &mut next {
        row.turn = 2;
    }
    assert_eq!(append_turns_bounded(&dir, &next, 10, 14), Stored::DayFull);
    let listing = list_turns(root.path(), None, 0);
    assert_eq!(
        listing.rows, turn,
        "the whole first turn, none of the second"
    );
    assert_eq!(listing.undercounted_days, ["2026-12-07"]);
}

/// #14808: per-request rows do not move credit. An agent whose handback names
/// another task keeps the bound task on every row, as the single row did.
#[test]
fn an_agent_row_keeps_the_bound_task_when_the_handback_names_another() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, _) = config_with_transcript();
    let dir = cfg.path().join("projects/p/s1/subagents");
    std::fs::create_dir_all(&dir).expect("mkdir subagents");
    let agent = dir.join("agent-a1.jsonl");
    let handback = r#"{"type":"assistant","requestId":"r-2","message":{"id":"m-2","content":[{"type":"text","text":"Task: zz-T09@0101 | done: other work"}],"stop_reason":"end_turn","usage":{"output_tokens":2}}}"#;
    let work = requested("m-1", "r-1", "tool_use", 3);
    std::fs::write(&agent, format!("{work}\n{handback}\n")).expect("agent transcript");
    begin_turn(root.path(), "s1", 0, None).expect("begin");
    let raw = agent.to_str().expect("utf-8");
    let bound = Some("zz-T01@0101");
    let outcome = record_agent_stop(
        root.path(),
        Some(cfg.path()),
        "s1",
        Some("a1"),
        bound,
        Some(raw),
    )
    .expect("an agent row");
    assert!(outcome.written(), "{outcome:?}");
    assert_eq!(outcome.records.len(), 2);
    assert_eq!(outcome.record.task.as_deref(), bound);
    for row in list_turns(root.path(), None, 0).rows {
        assert_eq!(row.task.as_deref(), bound, "credit stays on the binding");
        assert_eq!(row.agent_id.as_deref(), Some("a1"));
    }
}

/// #14808: a day of request rows at the planned volume fits twice under the
/// day cap. The row is a full per-request row with long ids and both gaps;
/// the volume is the measured busy day's estimate in `TURNS_DAY_CAP_BYTES`.
#[test]
fn a_busy_day_of_request_rows_fits_twice_under_the_day_cap() {
    const PLANNED_ROWS_PER_DAY: u64 = 128_700;
    const ROW_BUDGET_BYTES: u64 = 600;
    let mut row = TurnRecord::new(
        "0f8c2a4e-1b2d-4c6e-9a7b-3d5f7e9a1c2b",
        1234,
        TurnKind::Agent,
    );
    row.agent_id = Some("a0123456789abcdef".into());
    row.task = Some("zz-T00@0101".into());
    row.requested_task = row.task.clone();
    row.tokens = TurnTokens {
        input_tokens: 123_456,
        cache_creation_input_tokens: 123_456,
        cache_read_input_tokens: 12_345_678,
        output_tokens: 123_456,
    };
    row.request_id = Some("req_011CWabcdefghijklmnopqrstu".into());
    row.request_ts = Some("2026-12-29T23:59:59.123Z".into());
    row.model = Some("claude-opus-5-5".into());
    row.message_id = Some("msg_01ABCDEFGHIJKLMNOPQRSTUVWX".into());
    row.gap = vec![
        GAP_ATTEMPT_IDS_NOT_EXPOSED.into(),
        GAP_REQUEST_ID_MISSING.into(),
    ];
    let line = serde_json::to_string(&row).expect("json").len() as u64 + 1;
    assert!(line <= ROW_BUDGET_BYTES, "a request row is {line} B");
    // The larger of the measured row and its budget, so the check moves with the row.
    let day = PLANNED_ROWS_PER_DAY * line.max(ROW_BUDGET_BYTES);
    assert!(
        2 * day <= TURNS_DAY_CAP_BYTES,
        "the cap holds the planned day ({day} B) twice"
    );
}

/// #14808: `requested_task` and the credited `task` are both set, to the
/// stamp on a PM row and to the binding on an agent row.
#[test]
fn pm_and_agent_rows_carry_the_requested_and_the_credited_task() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = config_with_transcript();
    let fin = requested("m-1", "r-1", "end_turn", 2);
    let pm = pm_turn(
        root.path(),
        cfg.path(),
        &transcript,
        &[PROMPT, fin.as_str()],
    );
    let agent_dir = cfg.path().join("projects/p/s1/subagents");
    std::fs::create_dir_all(&agent_dir).expect("mkdir subagents");
    let agent_path = agent_dir.join("agent-a1.jsonl");
    std::fs::write(&agent_path, format!("{fin}\n")).expect("agent transcript");
    let raw = agent_path.to_str().expect("utf-8");
    let bound = Some("zz-T01@0101");
    let agent = record_agent_stop(
        root.path(),
        Some(cfg.path()),
        "s1",
        Some("a1"),
        bound,
        Some(raw),
    )
    .expect("an agent row");
    let rows = list_turns(root.path(), None, 0).rows;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows, [pm.records, agent.records].concat());
    let tasks: Vec<_> = rows
        .iter()
        .map(|r| (r.kind, r.requested_task.as_deref(), r.task.as_deref()))
        .collect();
    let expected = [
        (TurnKind::Pm, Some("zz-T00@0101"), Some("zz-T00@0101")),
        (TurnKind::Agent, bound, bound),
    ];
    assert_eq!(tasks, expected);
}

/// #14808: `limit` counts whole turns, so the listing never starts partway
/// through one; the row-count limit returned half of the oldest turn shown.
#[test]
fn a_turn_limit_never_returns_half_a_turn() {
    let root = tempfile::tempdir().expect("root");
    let dir = turns_dir_in(root.path());
    for turn in 1..=3 {
        let mut first = TurnRecord::new("s1", turn, TurnKind::Pm);
        first.ts = "2026-12-07T10:00:00Z".into();
        first.request_id = Some(format!("r-{turn}a"));
        let mut second = first.clone();
        second.request_id = Some(format!("r-{turn}b"));
        let rows = [first, second];
        assert_eq!(
            append_turns_bounded(&dir, &rows, TURNS_DAY_CAP_BYTES, TURNS_KEEP_DAYS),
            Stored::Written
        );
    }
    for (limit, want) in [
        (1, vec![3, 3]),
        (2, vec![2, 2, 3, 3]),
        (3, vec![1, 1, 2, 2, 3, 3]),
    ] {
        let turns: Vec<u64> = list_turns(root.path(), Some("s1"), limit)
            .rows
            .iter()
            .map(|r| r.turn)
            .collect();
        assert_eq!(turns, want, "limit {limit}");
    }
    assert_eq!(
        list_turns(root.path(), None, 0).rows.len(),
        6,
        "0 keeps all"
    );
}

/// #14808 read bound: with four days on disk, a small limit opens only the
/// newest day(s) its whole turns need; `0` opens every day.
#[test]
fn a_small_limit_reads_only_the_newest_days() {
    let root = tempfile::tempdir().expect("root");
    let dir = turns_dir_in(root.path());
    let days = ["2026-12-04", "2026-12-05", "2026-12-06", "2026-12-07"];
    for (turn, day) in (1..).zip(days) {
        let mut first = TurnRecord::new("s1", turn, TurnKind::Pm);
        first.ts = format!("{day}T10:00:00Z");
        first.request_id = Some(format!("r-{turn}a"));
        let mut second = first.clone();
        second.request_id = Some(format!("r-{turn}b"));
        let rows = [first, second];
        assert_eq!(
            append_turns_bounded(&dir, &rows, TURNS_DAY_CAP_BYTES, TURNS_KEEP_DAYS),
            Stored::Written
        );
    }
    let opened = std::cell::RefCell::new(Vec::new());
    let counting = |path: &Path| -> std::io::Result<String> {
        opened.borrow_mut().push(path.to_path_buf());
        std::fs::read_to_string(path)
    };
    for (limit, want_days, want_turns) in [
        (1, 1, vec![4, 4]),
        (2, 2, vec![3, 3, 4, 4]),
        (0, 4, vec![1, 1, 2, 2, 3, 3, 4, 4]),
    ] {
        opened.borrow_mut().clear();
        let listing = list_turns_with(root.path(), Some("s1"), limit, &counting);
        let turns: Vec<u64> = listing.rows.iter().map(|r| r.turn).collect();
        assert_eq!(turns, want_turns, "limit {limit}");
        let read = opened.borrow().len();
        assert_eq!(
            read,
            want_days,
            "limit {limit} opened {:?}",
            opened.borrow()
        );
    }
    assert_eq!(
        opened
            .borrow()
            .last()
            .map(|p| p.ends_with("2026-12-04.jsonl")),
        Some(true),
        "newest first, so the oldest day is read last"
    );
}
