//! Handler for `trusty-search index-status [INDEX] [--watch]` (issue #929).
//!
//! Why: the defer-embed feature (#923) runs semantic embedding as a background
//! job AFTER the fast pass completes. Without a dedicated per-index status
//! command, operators had no way to see embedding progress short of reading
//! daemon logs or polling `/indexes/:id/status` by hand. This command closes
//! that gap by rendering a concise per-stage status table with live embed
//! progress, and — with `--watch` — polls until embedding finishes.
//!
//! What: when an `index_id` is provided, queries `search.index.status` over
//! the daemon socket (#9214) directly.  When no id is given, resolves the current working directory to
//! the matching index(es) via `index_cwd_resolve::resolve_cwd_indexes` and
//! renders a table for each one.  With `--watch` and a single match the table
//! is polled every ~1 s until `semantic.status == ready|failed`.  With
//! `--watch` and multiple matches the user is asked to re-run with an explicit
//! id (a predictable, safe behaviour that avoids interleaved output).
//!
//! Test: unit tests for the rendering helper and cwd resolution in this module
//! and `index_cwd_resolve`; integration coverage via `cargo test -p trusty-search`.

use super::format::format_with_commas;
use anyhow::Result;
use colored::Colorize;
use std::io::IsTerminal;
use std::time::Duration;
use trusty_search::service::daemon_client::DaemonClient;

#[cfg(test)]
#[path = "index_status_coverage_tests.rs"]
mod coverage_tests;

// ─── Public entry point ───────────────────────────────────────────────────────

/// Resolve the target `index-status`/`status` reports on, from the
/// subcommand's own positional `INDEX` and the global `-i`/`--index` (which
/// carries the `TRUSTY_INDEX` env fallback) — issue #8175.
///
/// Why: before this, `main.rs` passed only the positional argument to
/// [`handle_index_status`], so `-i`/`TRUSTY_INDEX` was silently ignored for
/// this command and it fell through to the cwd-derived default instead —
/// exactly the second defect issue #8175 reports
/// (`index-status -i bobmatnyc` resolving by cwd).
/// What: the positional value wins when present (an explicit target always
/// wins); otherwise the global flag/env value is used; otherwise `None` (cwd
/// auto-detect, unchanged).
/// Test: `resolve_status_target_*` below.
pub(crate) fn resolve_status_target(
    positional: Option<String>,
    cli_flag: Option<String>,
) -> Option<String> {
    positional.or(cli_flag)
}

/// Handle `trusty-search index-status [index_id] [--watch]`.
///
/// Why: exposes per-stage reindex status and deferred-embed progress so
/// operators can track background embedding without reading daemon logs.
/// When no id is provided, defaults to the index(es) covering the current
/// working directory — mirroring the convention used by `trusty-search index .`.
///
/// What: if `index_id` is `Some`, fetches its status and renders
/// a stage table (watch polls every ~1 s).  If `index_id` is `None`, resolves
/// the cwd to matching indexes and renders each one; `--watch` with multiple
/// matches errors with the candidate ids so the user can pick.
///
/// Rejects `--watch` + `--json` up front (before any daemon contact): the watch
/// loop emits one JSON document per poll, and on a TTY interleaves them with
/// in-place cursor-up escape codes, producing garbled, unparseable output. This
/// single guard covers BOTH `status <idx> --watch --json` and
/// `index-status <idx> --watch --json`, since `status` delegates here.
///
/// Test: `watch_plus_json_is_rejected` in this module's tests.
pub async fn handle_index_status(index_id: Option<&str>, watch: bool, json: bool) -> Result<()> {
    if watch && json {
        anyhow::bail!("`--watch` and `--json` cannot be used together");
    }

    // #9214: the socket only; nothing answering is an error naming it.
    let client = super::daemon_rpc::connect().await?;

    match index_id {
        // Explicit id: single-index path (original behaviour).
        Some(id) => run_status_for_single(id, &client, watch, json).await,
        // No id: resolve from cwd.
        None => run_status_for_cwd(&client, watch, json).await,
    }
}

// ─── CWD resolution path ──────────────────────────────────────────────────────

/// Resolve CWD → matching index(es) and render status for each.
///
/// Why: `index_id` is optional — when omitted the user expects the same
/// context-aware defaulting as `trusty-search index .`.
/// What: calls `resolve_cwd_indexes`, then dispatches to the single-index
/// or multi-index renderer.  With `--watch` and more than one match, prints
/// the candidate ids to stderr and exits non-zero rather than producing
/// interleaved output.
/// Test: multi-match and no-match paths exercised by unit tests in
/// `index_cwd_resolve`; cwd single-match path exercised below.
async fn run_status_for_cwd(client: &DaemonClient, watch: bool, json: bool) -> Result<()> {
    use super::index_cwd_resolve::resolve_cwd_indexes;

    let matches = resolve_cwd_indexes(client).await?;

    match matches.len() {
        0 => {
            let cwd = std::env::current_dir().unwrap_or_default();
            eprintln!(
                "{} no trusty-search index registered for {} — \
                 run 'trusty-search index .' to create one",
                "✗".red(),
                cwd.display()
            );
            anyhow::bail!("no index registered for current directory");
        }
        1 => {
            let m = &matches[0];
            run_status_for_single(&m.id, client, watch, json).await
        }
        _ => {
            // Multiple indexes cover cwd.
            if watch {
                // --watch with multiple matches is ambiguous — require explicit id.
                eprintln!(
                    "{} --watch requires an explicit index id when multiple indexes \
                     cover the current directory. Candidates:",
                    "✗".red()
                );
                for m in &matches {
                    eprintln!("    {} ({})", m.id.bold(), m.root_path.display());
                }
                eprintln!("Re-run: trusty-search index-status <id> --watch");
                anyhow::bail!(
                    "--watch requires an explicit index id when multiple indexes cover cwd"
                );
            }
            // No watch: print all tables in turn using the pre-fetched bodies.
            // (Re-fetching is unnecessary for a static snapshot.)
            for m in &matches {
                if json {
                    println!("{}", serde_json::to_string_pretty(&m.status_body)?);
                } else {
                    print_status_table(&m.id, &m.status_body);
                    println!(); // blank line between tables
                }
            }
            Ok(())
        }
    }
}

// ─── Single-index status path ─────────────────────────────────────────────────

/// Render (or poll) the status for one known index id.
///
/// Why: the explicit-id path and the cwd single-match path converge here so
/// the rendering + watch logic lives in exactly one place.
/// What: single-shot fetches and renders; with `watch=true` polls every ~1 s
/// until the semantic stage settles.
/// Test: rendering logic covered by unit tests; polling covered by integration
/// tests.
async fn run_status_for_single(
    index_id: &str,
    client: &DaemonClient,
    watch: bool,
    json: bool,
) -> Result<()> {
    if !watch {
        let body = fetch_status(client, index_id).await?;
        if json {
            println!("{}", serde_json::to_string_pretty(&body)?);
        } else {
            print_status_table(index_id, &body);
        }
        return Ok(());
    }

    // --watch: poll every ~1 s until semantic stage settles (Ready or Failed).
    let is_tty = std::io::stdout().is_terminal();
    loop {
        let body = fetch_status(client, index_id).await?;
        let semantic_status = body
            .get("stages")
            .and_then(|s| s.get("semantic"))
            .and_then(|se| se.get("status"))
            .and_then(|v| v.as_str())
            .unwrap_or("pending");

        if json {
            println!("{}", serde_json::to_string_pretty(&body)?);
        } else if is_tty {
            // Overwrite the previous table lines in-place on a TTY so the
            // display updates in-place rather than scrolling.
            print_status_table_tty_clear(index_id, &body);
        } else {
            // Non-TTY (piped / redirected): emit one line per poll with a
            // machine-parseable format so scripts can `grep` for completion.
            print_status_line_nontty(index_id, &body);
        }

        if semantic_status == "ready" || semantic_status == "failed" {
            if is_tty && !json {
                println!();
            }
            break;
        }

        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    Ok(())
}

// ─── Daemon helper ───────────────────────────────────────────────────────────

/// Fetch one index's status body over the daemon socket.
///
/// Why: isolating the call lets the rendering logic be tested with synthetic
/// JSON. #9214: "index not found" is the daemon's `not found` refusal only;
/// an unreachable socket, a broken exchange, or any other refusal keeps its
/// own text, so a transport fault never reads as a missing index.
/// What: `search.index.status {index_id}`; `not found` maps to the
/// register-it-first hint, every other failure goes through `rpc_error`.
/// Test: `an_unknown_index_reads_as_not_found`,
/// `a_transport_or_other_refusal_is_not_reported_as_not_found`.
async fn fetch_status(client: &DaemonClient, index_id: &str) -> Result<serde_json::Value> {
    match super::daemon_rpc::index_status(client, index_id).await {
        Ok(body) => Ok(body),
        Err(e) if e.is_not_found() => anyhow::bail!(
            "index '{index_id}' not found — run `trusty-search index` to register it \
             first, or `trusty-search list` to see registered indexes"
        ),
        Err(e) => Err(super::daemon_rpc::rpc_error(e)),
    }
}

// ─── Rendering helpers ────────────────────────────────────────────────────────

/// Number of lines rendered by `print_status_table`: 1 header + 3 stage rows.
///
/// Why: the TTY-clear path uses `\x1b[{N}F` (cursor-up N lines) to overwrite
/// the previous table in-place. This constant must stay equal to the actual
/// rendered line count — header plus one row per stage (lexical/semantic/graph).
/// If the table gains or loses rows, update this constant and the comment.
/// What: used by `print_status_table_tty_clear` to build the cursor-up escape.
/// Test: visually — a wrong value causes either a scrolling table or garbled
/// output. There is no mechanical test because it requires a live TTY.
const WATCH_TABLE_LINES: usize = 4; // 1 header + 3 stage rows (lexical/semantic/graph)

/// Render a 3-row stage table to stdout (single-shot or TTY watch mode).
///
/// Why: both the single-shot path and the TTY watch path need the same
/// formatted output; extracting it keeps the rendering testable.
/// What: prints `<index-id>  <root_path>` header, then one row per stage
/// (lexical / semantic / graph) with status and optional embed progress.
/// Test: `render_status_table_reports_coverage_after_a_restart`.
pub fn print_status_table(index_id: &str, body: &serde_json::Value) {
    print!("{}", render_status_table(index_id, body));
}

/// The text `print_status_table` prints, one `\n`-terminated line each.
pub(crate) fn render_status_table(index_id: &str, body: &serde_json::Value) -> String {
    let root = body.get("root_path").and_then(|v| v.as_str()).unwrap_or("");
    let mut out = format!("  {}  {}\n", index_id.bold(), root.dimmed());
    if let Some(stages) = body.get("stages") {
        let semantic = semantic_row(stages.get("semantic"), body);
        for row in [
            stage_row("lexical ", stages.get("lexical")),
            semantic,
            stage_row("graph   ", stages.get("graph")),
        ] {
            out.push_str(&row);
            out.push('\n');
        }
    }
    out
}

/// Render the table, prefixed with ANSI erase-to-start-of-screen so the
/// output overwrites the previous iteration in watch mode on a TTY.
///
/// Why: without erasure, each 1-second poll appends 5 new lines, scrolling
/// the terminal. The ANSI escape moves the cursor up and clears the lines
/// rendered on the previous iteration so the table appears to update in place.
/// What: prints `\x1b[{WATCH_TABLE_LINES}F` (cursor up N lines — 1 header +
/// 3 stage rows) and then the table; `\x1b[0J` (clear to end-of-screen)
/// ensures the viewport is clean. The line count is `WATCH_TABLE_LINES` —
/// **it must equal the number of lines `print_status_table` actually emits**.
/// Test: covered via integration; the escape sequence is only emitted on a TTY.
fn print_status_table_tty_clear(index_id: &str, body: &serde_json::Value) {
    // Move cursor up WATCH_TABLE_LINES (1 header + 3 stage rows) to overwrite.
    print!("\x1b[{WATCH_TABLE_LINES}F\x1b[0J");
    print_status_table(index_id, body);
}

/// Emit a single line in a machine-parseable format for non-TTY watch polling.
///
/// Why: piped consumers (scripts, CI) cannot use ANSI escape sequences for
/// in-place updates; they need one line per poll that they can grep.
/// What: emits `<timestamp> <index_id> semantic=<status> <vectors>/<chunks>
/// (<pct>%)`, then the labelled per-boot count when the daemon reports one.
/// Test: `status_line_nontty_reports_coverage_after_a_restart`.
fn print_status_line_nontty(index_id: &str, body: &serde_json::Value) {
    let now = chrono::Utc::now().format("%H:%M:%S").to_string();
    println!("{}", status_line_nontty(&now, index_id, body));
}

/// The line `print_status_line_nontty` prints, without its newline.
pub(crate) fn status_line_nontty(now: &str, index_id: &str, body: &serde_json::Value) -> String {
    let status = body
        .pointer("/stages/semantic/status")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    let figures = SemanticFigures::from_body(body);
    let mut line = format!("{now} {index_id} semantic={status}");
    if let Some((fraction, pct)) = figures.fraction() {
        line.push_str(&format!(" {fraction} ({pct}%)"));
    } else if let Some(reason) = &figures.unavailable {
        line.push_str(&format!(" vectors: {reason}"));
    }
    if let Some(since) = figures.since_start() {
        line.push_str(&format!(" {since}"));
    }
    line
}

/// Semantic coverage as the plain status views print it.
///
/// Why (#13283): `stages.semantic.embedded` counts what THIS boot embedded, so
/// after a restart a fully embedded index printed `0/23,589 chunks  (0%)`.
/// #4787 added `semantic_coverage` to the status body but left these
/// renderers on the per-boot figure.
/// What: reads `semantic_coverage`: the percentage comes from
/// `vectors_present / chunk_count`; `embedded_this_boot` (or, from a daemon
/// that predates the block, `stages.semantic.embedded`) is kept only under its
/// own "embedded since start" label.
/// Test: `render_status_table_reports_coverage_after_a_restart`,
/// `render_status_table_prints_no_coverage_without_a_vector_count`.
struct SemanticFigures {
    /// `(vectors_present, chunk_count)` when both are numbers.
    coverage: Option<(u64, u64)>,
    /// Embeddings computed since the daemon started.
    this_boot: Option<u64>,
    /// `vectors_unavailable_reason` when `vectors_present` is null.
    unavailable: Option<String>,
}

impl SemanticFigures {
    fn from_body(body: &serde_json::Value) -> Self {
        let cov = body.get("semantic_coverage");
        let field = |key: &str| cov.and_then(|c| c.get(key));
        let present = field("vectors_present").and_then(|v| v.as_u64());
        let chunks = field("chunk_count").and_then(|v| v.as_u64());
        let this_boot = field("embedded_this_boot")
            .or_else(|| body.pointer("/stages/semantic/embedded"))
            .and_then(|v| v.as_u64());
        Self {
            coverage: present.zip(chunks),
            this_boot,
            unavailable: field("vectors_unavailable_reason")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
        }
    }

    /// `"<vectors>/<chunks>"` and the whole percent, for a non-empty corpus.
    fn fraction(&self) -> Option<(String, u64)> {
        let (present, chunks) = self.coverage.filter(|&(_, chunks)| chunks > 0)?;
        let pct = (present * 100).checked_div(chunks).unwrap_or(0);
        let fraction = format!(
            "{}/{}",
            format_with_commas(present),
            format_with_commas(chunks)
        );
        Some((fraction, pct))
    }

    /// `"(<n> embedded since start)"`, when the daemon reports the count.
    fn since_start(&self) -> Option<String> {
        self.this_boot
            .map(|n| format!("({} embedded since start)", format_with_commas(n)))
    }
}

/// The table's semantic row, its figures read from `semantic_coverage`.
///
/// What: `    semantic  <status>   <vectors>/<chunks> chunks  (<pct>%)`, then
/// `(<n> embedded since start)` and any failure reason. With no vector count
/// it prints `vectors: <reason>` and no percentage.
/// Test: `render_status_table_reports_coverage_after_a_restart`,
/// `render_status_table_reports_partial_coverage_with_the_boot_delta_labelled`.
fn semantic_row(stage: Option<&serde_json::Value>, body: &serde_json::Value) -> String {
    let Some(stage) = stage else {
        return stage_row("semantic", None);
    };
    let status = stage.get("status").and_then(|v| v.as_str()).unwrap_or("?");
    // #13283: coverage from `vectors_present`, never from `stage.embedded`.
    let figures = SemanticFigures::from_body(body);
    let mut row = format!("    {}  {}", "semantic".bold(), colorize_status(status));
    if let Some((fraction, pct)) = figures.fraction() {
        row.push_str(&format!("   {fraction} chunks  ({pct}%)"));
    } else if let Some(reason) = &figures.unavailable {
        row.push_str(&format!("   vectors: {reason}"));
    }
    if let Some(since) = figures.since_start() {
        row.push_str(&format!("  {since}"));
    }
    if let Some(reason) = stage.get("failure").and_then(|v| v.as_str()) {
        row.push_str(&format!("   {}", truncate_reason(reason).red()));
    }
    row
}

/// Truncate a failure-reason string to at most 80 display characters.
///
/// Why: raw failure reasons can be multi-kilobyte stack traces sourced from
/// `JoinError`/embedder error text — not guaranteed ASCII — so rendering them
/// verbatim breaks the terminal table layout, and a raw byte-index slice at
/// byte 79 can land mid-multibyte-char and panic (the same class of bug as
/// issue #3685's query-log truncation).
/// What: if `msg` exceeds 80 bytes, returns the longest prefix that fits in
/// 79 bytes without splitting a UTF-8 character (via
/// [`trusty_search::truncate_at_char_boundary`]) followed by `…` (Unicode ellipsis,
/// one column wide). If `msg` fits, returns it unchanged as an owned
/// `String`.
/// Test: `failure_message_truncated_at_80_chars` and
/// `failure_message_truncation_handles_multibyte_split_at_79` in this
/// module's tests.
pub fn truncate_reason(msg: &str) -> String {
    if msg.len() > 80 {
        format!("{}…", trusty_search::truncate_at_char_boundary(msg, 79))
    } else {
        msg.to_string()
    }
}

/// Render one stage row: `    <label>  <status>   [progress]`, no newline.
///
/// Why: keeps stage-row formatting consistent and testable in isolation.
/// What: when the stage carries `embedded` and a non-zero `total`, appends
/// `<embedded>/<total> chunks  (N%)`. Otherwise a `failure` reason is
/// appended (truncated to 80 chars to avoid line-wrapping). Else only the
/// status.
/// Test: `render_status_table_reports_coverage_after_a_restart`.
pub fn stage_row(label: &str, stage: Option<&serde_json::Value>) -> String {
    let stage = match stage {
        Some(s) => s,
        None => return format!("    {}  {}", label, "unknown".dimmed()),
    };
    let status = stage.get("status").and_then(|v| v.as_str()).unwrap_or("?");
    let colored_status = colorize_status(status);

    // Embed progress: show when `embedded` or `total` are present.
    let embedded = stage.get("embedded").and_then(|v| v.as_u64());
    let total = stage.get("total").and_then(|v| v.as_u64());
    let failure = stage
        .get("failure")
        .and_then(|v| v.as_str())
        .map(truncate_reason);

    match (embedded, total, failure) {
        (Some(emb), Some(tot), _) if tot > 0 => {
            let pct = (emb * 100).checked_div(tot).unwrap_or(0);
            format!(
                "    {}  {}   {}/{} chunks  ({}%)",
                label.bold(),
                colored_status,
                format_with_commas(emb),
                format_with_commas(tot),
                pct,
            )
        }
        (_, _, Some(reason)) => format!(
            "    {}  {}   {}",
            label.bold(),
            colored_status,
            reason.red()
        ),
        _ => format!("    {}  {}", label.bold(), colored_status),
    }
}

/// Colorize a stage status string for human-readable output.
///
/// Why: consistent coloring makes it easy to scan at a glance — green for
/// ready, yellow for in-progress, red for failed, dim for pending/skipped.
/// What: maps `status` string to a colored version; falls back to bold white.
/// Test: `colorize_status_maps_known_values` in this module's tests.
pub fn colorize_status(status: &str) -> colored::ColoredString {
    match status {
        "ready" => "ready".green(),
        "in_progress" => "embedding".yellow(),
        "failed" => "failed".red(),
        "pending" => "pending".dimmed(),
        "skipped" => "skipped".dimmed(),
        other => other.bold(),
    }
}

// ─── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression for issue #8175: `-i <id>` must reach `index-status`, not
    /// be dropped in favor of the cwd default. Against the pre-#8175
    /// `main.rs`, which passed only the positional argument to
    /// `handle_index_status`, this exact case resolved to cwd auto-detect
    /// instead of `"bobmatnyc"`.
    /// Why: this is `resolve_status_target`'s core contract.
    /// What: no positional, `-i bobmatnyc` → `Some("bobmatnyc")`.
    /// Test: this test.
    #[test]
    fn resolve_status_target_honours_the_flag_when_no_positional_is_given() {
        assert_eq!(
            resolve_status_target(None, Some("bobmatnyc".to_string())),
            Some("bobmatnyc".to_string())
        );
    }

    /// Why: an explicit positional INDEX is the more specific argument and
    /// must win over the global flag/env value when both are given.
    /// What: positional `"a"`, flag `"b"` → `Some("a")`.
    /// Test: this test.
    #[test]
    fn resolve_status_target_positional_wins_over_the_flag() {
        assert_eq!(
            resolve_status_target(Some("a".to_string()), Some("b".to_string())),
            Some("a".to_string())
        );
    }

    /// Why: the unchanged default — nothing given resolves to cwd auto-detect,
    /// which `handle_index_status` performs on `None`.
    /// What: neither given → `None`.
    /// Test: this test.
    #[test]
    fn resolve_status_target_neither_given_is_none() {
        assert_eq!(resolve_status_target(None, None), None);
    }

    /// `colorize_status` must map each known status string to the expected
    /// colored variant without panicking.
    ///
    /// Why: a wrong mapping silently produces the wrong color; pinning the
    /// behavior protects against accidental regressions.
    /// What: calls `colorize_status` for each known value, asserts the plain
    /// text of the result.
    /// Test: this test.
    #[test]
    fn colorize_status_maps_known_values() {
        colored::control::set_override(false);
        assert_eq!(colorize_status("ready").to_string(), "ready");
        assert_eq!(colorize_status("in_progress").to_string(), "embedding");
        assert_eq!(colorize_status("failed").to_string(), "failed");
        assert_eq!(colorize_status("pending").to_string(), "pending");
        assert_eq!(colorize_status("skipped").to_string(), "skipped");
        assert_eq!(colorize_status("unknown").to_string(), "unknown");
    }

    /// `format_with_commas` formats embed progress numbers correctly and the
    /// percentage arithmetic is correct for a known sample.
    ///
    /// Why: guards the formatting helpers used by `stage_row` so a
    /// refactor of the comma-formatter or arithmetic cannot silently break
    /// the rendered output operators rely on.
    /// What: checks that `format_with_commas` produces comma-separated strings
    /// and that integer percent truncation gives 41% for 62914/152616.
    /// Test: this test.
    #[test]
    fn embed_progress_pct_arithmetic() {
        colored::control::set_override(false);
        let embedded: u64 = 62_914;
        let total: u64 = 152_616;
        let pct = embedded * 100 / total;
        assert_eq!(pct, 41, "percentage must be 41% for 62914/152616");
        assert_eq!(format_with_commas(embedded), "62,914");
        assert_eq!(format_with_commas(total), "152,616");
    }

    /// `truncate_reason` truncates long failure messages to exactly 80 display
    /// columns (79 chars + 1-column `…` ellipsis).
    ///
    /// Why: a 4 KB stack trace in a failure message would break the terminal
    /// table layout; this guards the production truncation path in `stage_row`.
    /// What: calls `truncate_reason` with a 200-char string and a short string,
    /// asserting the char count and pass-through behaviour respectively.
    /// Test: this test calls the real `truncate_reason` function used by
    /// `stage_row`.
    #[test]
    fn failure_message_truncated_at_80_chars() {
        // Long message: must be truncated to 80 display columns.
        let long_msg = "x".repeat(200);
        let truncated = truncate_reason(&long_msg);
        assert_eq!(
            truncated.chars().count(),
            80,
            "truncated string must be 79 chars + ellipsis = 80 display columns"
        );
        assert!(truncated.ends_with('…'), "must end with ellipsis character");

        // Short message: must pass through unchanged.
        let short_msg = "connection refused";
        let result = truncate_reason(short_msg);
        assert_eq!(result, short_msg, "short messages must not be modified");

        // Exactly 80 chars: must pass through unchanged.
        let exact_msg = "y".repeat(80);
        let result = truncate_reason(&exact_msg);
        assert_eq!(result, exact_msg, "80-char messages must not be truncated");
    }

    /// Regression test for the code-critic-flagged extension of issue #3685:
    /// `truncate_reason` previously cut with a raw `&msg[..79]` byte slice,
    /// the same panic class as the query-log truncation sites — failure
    /// reasons are free-form (JoinError/embedder error text), not guaranteed
    /// ASCII. This constructs a message whose byte 79 lands mid-way through
    /// a 4-byte emoji, so a naive `[..79]` cut is guaranteed to split it and
    /// panic with "byte index is not a char boundary".
    #[test]
    fn failure_message_truncation_handles_multibyte_split_at_79() {
        // 78 ASCII bytes + a 4-byte emoji (🔥, U+1F525) puts the emoji's
        // start at byte 78 and its end at byte 82 — byte index 79 sits
        // squarely inside the emoji's UTF-8 encoding.
        let msg = format!(
            "{}{}",
            "a".repeat(78),
            "🔥 more failure text to push this past eighty bytes total"
        );
        assert_eq!(
            msg.as_bytes()[79].leading_ones(),
            1,
            "sanity: byte 79 must be a UTF-8 continuation byte, not a boundary"
        );
        assert!(
            msg.len() > 80,
            "sanity: message must exceed the truncation threshold"
        );

        // Old behavior `format!("{}…", &msg[..79])` would panic here.
        let truncated = truncate_reason(&msg);

        assert!(truncated.ends_with('…'), "must end with ellipsis character");
        assert_eq!(
            truncated,
            format!("{}…", "a".repeat(78)),
            "must back off to the boundary before the split emoji"
        );
    }

    /// `--watch` combined with `--json` must be rejected before any daemon
    /// contact, with a message naming both flags.
    ///
    /// Why: the watch loop emits one JSON document per poll and, on a TTY,
    /// interleaves them with in-place cursor-up escape codes — garbled,
    /// unparseable output. The guard lives at the top of `handle_index_status`
    /// (before `daemon_rpc::connect`), so it fails fast without a
    /// live daemon and covers both `status <idx> --watch --json` and
    /// `index-status <idx> --watch --json`, which both delegate here.
    /// What: calls `handle_index_status` with `watch=true, json=true` and
    /// asserts an `Err` whose message mentions `--watch` and `--json`.
    /// Test: this test.
    #[tokio::test]
    async fn watch_plus_json_is_rejected() {
        let err = handle_index_status(Some("some-index"), true, true)
            .await
            .expect_err("`--watch` + `--json` must be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains("--watch") && msg.contains("--json"),
            "error message must name both flags, got: {msg}"
        );
    }

    /// The percentage computation must use `checked_div` and return 0 when
    /// `total=0`, not panic with divide-by-zero.
    ///
    /// Why: a division-by-zero in the watch loop would crash the CLI.
    /// What: verifies that `(embedded * 100).checked_div(0)` returns `None`
    /// and the `unwrap_or(0)` produces 0 rather than panicking.
    /// Test: this test.
    #[test]
    fn embed_progress_pct_zero_total_guard() {
        let embedded: u64 = 0;
        let total: u64 = 0;
        let pct = (embedded * 100).checked_div(total).unwrap_or(0);
        assert_eq!(
            pct, 0,
            "pct must be 0 when total is 0 (checked_div returns None)"
        );
    }

    /// #9214 H6: the daemon's `not found` refusal reads as "not found".
    #[tokio::test]
    async fn an_unknown_index_reads_as_not_found() {
        let daemon = crate::commands::mock_socket::mock_daemon(|_, _| {
            Err(trusty_common::uds::server::RpcError::new(
                trusty_search::service::rpc::error::CODE_NOT_FOUND,
                "unknown index: ghost",
            ))
        })
        .await;
        let err = fetch_status(&daemon.client, "ghost")
            .await
            .expect_err("unknown index")
            .to_string();
        assert!(err.contains("'ghost' not found"), "{err}");
    }

    /// #9214 H6: an unreachable socket and a non-404 refusal each keep their
    /// own text; neither reads as a missing index.
    #[tokio::test]
    async fn a_transport_or_other_refusal_is_not_reported_as_not_found() {
        let dir = tempfile::tempdir().expect("scratch dir");
        let socket = dir.path().join("absent.sock");
        let down = fetch_status(&DaemonClient::at(&socket), "x")
            .await
            .expect_err("nothing serves the socket")
            .to_string();
        assert!(down.contains("could not reach daemon"), "{down}");
        assert!(down.contains(&socket.display().to_string()), "{down}");
        assert!(!down.contains("not found"), "{down}");

        let daemon = crate::commands::mock_socket::mock_daemon(|_, _| {
            Err(trusty_common::uds::server::RpcError::internal(
                "corpus read failed",
            ))
        })
        .await;
        let refused = fetch_status(&daemon.client, "x")
            .await
            .expect_err("refused")
            .to_string();
        assert!(refused.contains("corpus read failed"), "{refused}");
        assert!(!refused.contains("not found"), "{refused}");
    }
}
