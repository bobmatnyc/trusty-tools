//! Read side of the per-turn ledger: `tm turns` (#12897).
//!
//! Why: issue #12897 criterion 1 — turn records must be readable by a `tm`
//! command, and a day whose rows were dropped at the cap must not read as a
//! quiet day.
//! What: [`list_turns`] reads the `<day>.jsonl` files under
//! [`turns_dir_in`](crate::core::turn_ledger::turns_dir_in) newest day first,
//! filters by session, keeps the newest `limit` whole turns (#14808), reading
//! no older day than they need, and names each day with a `<day>.dropped`
//! counter as undercounted. [`render_turns`] prints the text
//! form.
//! Test: `a_record_round_trips_through_the_reader_with_a_null_task`,
//! `a_malformed_ledger_line_is_skipped_by_the_reader`,
//! `a_full_day_is_not_written_and_reads_as_undercounted`.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::core::savings_opportunity::is_day;
use crate::core::turn_ledger::{TurnKind, TurnRecord, turns_dir_in};

/// What `tm turns` shows.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct TurnListing {
    /// Matching rows, oldest first, at most the requested number of turns.
    pub rows: Vec<TurnRecord>,
    /// Days whose file hit the cap and dropped rows (`<day>.dropped` exists).
    pub undercounted_days: Vec<String>,
    /// Lines that were neither a row nor the day-full sentinel.
    pub skipped_lines: usize,
}

/// Read the turns ledger under `root`.
///
/// What: `session` keeps only that session's rows; `limit` keeps the newest
/// `limit` turns, each with all its rows (`0` keeps all; #14808). Days are
/// read newest first and the read stops once `limit` turns are held, so older
/// days are never opened; `skipped_lines` counts the days read. Every day's
/// `<day>.dropped` counter is still checked. An absent or unreadable directory
/// or day file reads as empty; a line that does not parse is counted in
/// `skipped_lines` and the listing goes on. The `day_full` sentinel line is
/// skipped without counting.
/// Test: `a_malformed_ledger_line_is_skipped_by_the_reader`,
/// `a_turn_limit_never_returns_half_a_turn`,
/// `a_small_limit_reads_only_the_newest_days`.
pub fn list_turns(root: &Path, session: Option<&str>, limit: usize) -> TurnListing {
    list_turns_with(root, session, limit, &|path| std::fs::read_to_string(path))
}

/// How one day file is read; a parameter so a test can count the reads.
pub(crate) type ReadDay<'a> = dyn Fn(&Path) -> std::io::Result<String> + 'a;

/// [`list_turns`] with the day-file read as a parameter.
pub(crate) fn list_turns_with(
    root: &Path,
    session: Option<&str>,
    limit: usize,
    read: &ReadDay<'_>,
) -> TurnListing {
    let dir = turns_dir_in(root);
    let mut listing = TurnListing::default();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return listing;
    };
    let mut days: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let day = name
                .strip_suffix(".jsonl")
                .or_else(|| name.strip_suffix(".dropped"))?;
            is_day(day).then(|| day.to_string())
        })
        .collect();
    days.sort_unstable();
    days.dedup();
    for day in &days {
        if dir.join(format!("{day}.dropped")).exists() {
            listing.undercounted_days.push(day.clone());
        }
    }
    // #14808: newest day first; stop once the limit's whole turns are held.
    let mut newest_first: Vec<Vec<TurnRecord>> = Vec::new();
    let mut turns = 0;
    for day in days.iter().rev() {
        if limit > 0 && turns >= limit {
            break;
        }
        let Ok(text) = read(dir.join(format!("{day}.jsonl")).as_path()) else {
            continue;
        };
        let mut rows = Vec::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            match serde_json::from_str::<TurnRecord>(line) {
                Ok(row) if session.is_none_or(|s| row.session_id == s) => rows.push(row),
                Ok(_) => {}
                Err(_) if is_day_full_marker(line) => {}
                Err(_) => listing.skipped_lines += 1,
            }
        }
        turns += count_turns(&rows);
        newest_first.push(rows);
    }
    // #14808: the oldest day read may hold more turns than the limit needs.
    if limit > 0
        && turns > limit
        && let Some(oldest) = newest_first.last_mut()
    {
        let wanted = count_turns(oldest).saturating_sub(turns - limit);
        let keep_from = newest_turns_start(oldest, wanted.max(1));
        oldest.drain(..keep_from);
    }
    listing.rows = newest_first.into_iter().rev().flatten().collect();
    listing
}

/// The key a turn's rows share: session, PM turn, kind and agent.
fn turn_key(row: &TurnRecord) -> (&str, u64, TurnKind, Option<&str>) {
    (
        row.session_id.as_str(),
        row.turn,
        row.kind,
        row.agent_id.as_deref(),
    )
}

/// How many turns `rows` holds: runs of consecutive rows with one [`turn_key`].
fn count_turns(rows: &[TurnRecord]) -> usize {
    let mut count = 0;
    let mut current = None;
    for row in rows {
        let this = turn_key(row);
        if current != Some(this) {
            count += 1;
            current = Some(this);
        }
    }
    count
}

/// Index of the first row of the newest `limit` turns in `rows`; `0` keeps all.
///
/// Why: #14808 — a turn is several rows, and a row limit could start the
/// listing partway through one, so a per-turn sum of the oldest turn shown
/// would be wrong.
/// What: a turn is a run of consecutive rows sharing [`turn_key`]; the walk
/// goes from the newest row back and stops at the start of the `limit`-th
/// run. `limit` `0` keeps every row. A day file holds whole batches, so the
/// runs of one day never continue into another.
/// Test: `a_turn_limit_never_returns_half_a_turn`.
fn newest_turns_start(rows: &[TurnRecord], limit: usize) -> usize {
    if limit == 0 {
        return 0;
    }
    let mut turns = 0;
    let mut start = rows.len();
    let mut current = None;
    for (index, row) in rows.iter().enumerate().rev() {
        let this = turn_key(row);
        if current != Some(this) {
            if turns == limit {
                break;
            }
            turns += 1;
            current = Some(this);
        }
        start = index;
    }
    start
}

/// Whether `line` is the day file's `day_full` sentinel.
fn is_day_full_marker(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .is_ok_and(|v| v.get("event").and_then(serde_json::Value::as_str) == Some("day_full"))
}

/// The text form of `listing`, one row per line.
///
/// What: #14808 — a row with a `request_id` or `model` adds `req=` and
/// `model=`; a row without them prints exactly as before.
/// Test: `a_full_day_is_not_written_and_reads_as_undercounted`,
/// `a_two_request_turn_writes_one_row_per_request`.
pub fn render_turns(listing: &TurnListing) -> String {
    let mut out = String::new();
    if listing.rows.is_empty() {
        out.push_str("no turn records\n");
    }
    for row in &listing.rows {
        let kind = match row.kind {
            TurnKind::Pm => "pm",
            TurnKind::Agent => "agent",
        };
        let _ = write!(
            out,
            "{} {} turn={} {kind} agent={} task={} in={} cache_write={} cache_read={} out={}",
            row.ts,
            row.session_id,
            row.turn,
            row.agent_id.as_deref().unwrap_or("-"),
            row.task.as_deref().unwrap_or("-"),
            row.tokens.input_tokens,
            row.tokens.cache_creation_input_tokens,
            row.tokens.cache_read_input_tokens,
            row.tokens.output_tokens,
        );
        // #14808: a per-request row names its request; an older row prints as before.
        if let Some(request) = &row.request_id {
            let _ = write!(out, " req={request}");
        }
        if let Some(model) = &row.model {
            let _ = write!(out, " model={model}");
        }
        if row.truncated {
            out.push_str(" TRUNCATED");
        }
        if row.incomplete {
            out.push_str(" INCOMPLETE");
        }
        if let Some(error) = &row.error {
            let _ = write!(out, " error={error}");
        }
        out.push('\n');
    }
    for day in &listing.undercounted_days {
        let _ = writeln!(out, "UNDERCOUNTED {day}: rows were dropped at the day cap");
    }
    if listing.skipped_lines > 0 {
        let _ = writeln!(out, "skipped {} malformed line(s)", listing.skipped_lines);
    }
    out
}
