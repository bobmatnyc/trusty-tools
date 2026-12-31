//! The `tm ls` / `tm session ls` table renderer.
//!
//! Why: extracted from `managed.rs`, which sits within a couple of dozen SLOC
//! of the 500-SLOC production cap. Table rendering is a self-contained concern
//! — column widths, per-column color, and the two row shapes — so it splits
//! cleanly, mirroring the `session_picker.rs` → `session_picker_render.rs`
//! precedent.
//!
//! What: [`render_session_table`](crate::commands::managed_render::render_session_table) resolves the color gate once and prints the
//! header plus one row per session; [`format_ls_row`](crate::commands::managed_render::format_ls_row) and
//! [`format_tombstone_row`](crate::commands::managed_render::format_tombstone_row) are the pure row formatters; [`format_state_column`](crate::commands::managed_render::format_state_column)
//! and the two small text helpers came across unchanged.
//!
//! Color, and why padding had to change with it: `NUM`, `ID`, and `NAME` are
//! colored in DISTINCT hues. `NUM` and `NAME` must not share one — a name's
//! trailing `NN` is a per-project serial from `allocate_serial` that reuses
//! gaps, while `NUM` is a global slot, so `tm-foo-01` sitting at `NUM 1` is
//! coincidence. 57 currently listed sessions end in `-01`; one hue across both
//! columns would assert a correspondence that does not exist. Colored text also
//! breaks `{:<N}`, which counts an ANSI escape's bytes as width while the
//! terminal draws none of them — hence `pad_visible`, which measures the
//! visible text and appends the padding outside the escape.
//!
//! #8506: a row whose state has a color (active, stopped, dead, attached,
//! provisioning, decommissioned) is painted whole in it instead; the column hues remain only on
//! a row whose state maps to no color.
//!
//! Test: `format_tombstone_row_*`, `format_state_column_*`, `truncate_*`,
//! `short_timestamp_*`, and the color/alignment cases in `managed_tests.rs`.

use trusty_mpm::client::ManagedSessionSummary;
use trusty_mpm::session_manager::SessionKind;

use super::session_picker_render::{DEAD_COLOR, StateColor, colorize, session_color};

/// Hue for the `NUM` column — the stable, global slot number (#3034).
const NUM_COLOR: StateColor = StateColor::Magenta;

/// Hue for the `ID` column — dimmed, because the full UUID is the widest thing
/// on the row and the least often read: it exists to be copy-pasted, not
/// scanned. Dimming pushes it behind `NUM`/`NAME` without hiding it, and it is
/// a third hue so no two adjacent columns share one.
const ID_COLOR: StateColor = StateColor::Dim;

/// Hue for the `NAME` column, deliberately different from [`NUM_COLOR`].
const NAME_COLOR: StateColor = StateColor::Cyan;

/// Rendered width of the `NUM` column.
const NUM_WIDTH: usize = 5;

/// Rendered width of the `ID` column — a full UUID is exactly 36 chars.
const ID_WIDTH: usize = 36;

/// Rendered width of the `NAME` column; names are truncated to match.
const NAME_WIDTH: usize = 24;

/// Rendered width of the `TASK` column; tasks are truncated to match.
const TASK_WIDTH: usize = 30;

/// Rendered width of the `START` column — the turn-1 startup context (#7424).
///
/// Why: the widest cell it holds is a six-character `1234k`-shaped figure plus
/// the header's own five, so five is the floor and the column never grows.
/// What: the padding applied to [`format_startup_cell`]'s output.
/// Test: `ls_row_renders_the_startup_context_column`.
const STARTUP_WIDTH: usize = 5;

/// Floor for the `STATE` column, preserving the pre-#4061 table shape when no
/// row carries an annotation.
const STATE_MIN_WIDTH: usize = 14;

/// Left-align `text` in a `width`-wide column, coloring only the text itself.
///
/// Why: `{:<width}` pads to the formatted value's char count. An ANSI-wrapped
/// string carries ~9 extra chars the terminal never draws, so every colored
/// column would come out that much narrow and the table would stagger. Padding
/// outside the escape keeps the visible width exact, and keeps the plain
/// (`use_color == false`) output byte-identical to the pre-color table.
/// What: colorizes `text`, then appends `width - text.chars().count()` spaces —
/// `chars().count()` being the same measure `{:<width}` uses for a `&str`. An
/// over-wide `text` gets no padding rather than a negative count (callers
/// truncate first).
/// Test: `ls_row_alignment_matches_with_and_without_color`.
fn pad_visible(text: &str, width: usize, color: StateColor, use_color: bool) -> String {
    let pad = width.saturating_sub(text.chars().count());
    format!("{}{}", colorize(text, color, use_color), " ".repeat(pad))
}

/// Report that `tm ls -a` matched nothing.
///
/// Why: an empty table under `-a` is a legitimate answer — nobody is attached
/// to anything — and printing a bare header (or nothing) leaves the operator
/// unable to tell that apart from a broken filter or an unreachable daemon.
/// The distinct wording also keeps it from reading as "you have no sessions",
/// which `render_session_table`'s "no managed sessions" would wrongly imply
/// while a dozen detached sessions are running.
/// What: prints `no attached sessions[ for <slug>]`, mirroring
/// [`render_session_table`]'s empty-list phrasing. The caller returns `Ok(())`,
/// so the exit status is 0.
/// Test: `render_no_attached_sessions_*` in `tests_behavior_d_tests.rs`.
pub(crate) fn render_no_attached_sessions(source_id: Option<&str>) {
    println!("{}", no_attached_sessions_line(source_id));
}

/// The exact line [`render_no_attached_sessions`] prints, as a pure value.
///
/// Why: splitting the string from the `println!` is what makes the message
/// assertable in a unit test without capturing stdout.
/// Test: `render_no_attached_sessions_line_unscoped`,
/// `render_no_attached_sessions_line_scoped_to_source_id`.
pub(crate) fn no_attached_sessions_line(source_id: Option<&str>) -> String {
    match source_id {
        Some(sid) => format!("no attached sessions for {sid}"),
        None => "no attached sessions".to_string(),
    }
}

/// Render the static `tm session ls` / `tm ls` table for a scoped session list.
///
/// Why: both the static list command and the `tm ls` connector's non-picker path
/// (0 sessions, or a piped/`--json`/`--all` invocation) must print the identical
/// table, so the row formatting lives in one place rather than being duplicated
/// across the two entry points.
/// What: prints a "no managed sessions[ for <slug>]" line when the list is empty;
/// otherwise prints the header + one row per session via [`format_ls_row`] (or
/// [`format_tombstone_row`] for a tombstoned slot). The color gate is resolved
/// ONCE here, at the I/O boundary, from STDOUT's TTY-ness — this table is
/// written with `println!`, so the picker's stderr gate would leak escapes into
/// `tm ls | grep`.
/// Test: `ls_source_id_filter_selects_correct_slug` covers the scoping seam; the
/// table bytes are exercised by `tests/session_manager_mvp.rs`; the row
/// formatters carry their own unit tests.
pub(crate) fn render_session_table(sessions: &[ManagedSessionSummary], source_id: Option<&str>) {
    use std::io::IsTerminal as _;
    if sessions.is_empty() {
        if let Some(sid) = source_id {
            println!("no managed sessions for {sid}");
        } else {
            println!("no managed sessions");
        }
        return;
    }
    let use_color = super::session_picker_render::table_use_color(std::io::stdout().is_terminal());
    let state_width = state_column_width(sessions);
    println!(
        "{:<NUM_WIDTH$}  {:<ID_WIDTH$}  {:<state_width$}  {:<NAME_WIDTH$}  {:<TASK_WIDTH$}  \
         {:<STARTUP_WIDTH$}  CREATED",
        "NUM", "ID", "STATE", "NAME", "TASK", "START"
    );
    // #7424: resolved once for the whole table rather than per row — every row
    // reads the same framework root, and a listing of 50 sessions must not
    // re-run the `--root` / `TRUSTY_MPM_ROOT` / XDG chain 50 times.
    let root = super::managed_root::resolve_managed_paths(None)
        .ok()
        .map(|paths| paths.root);
    for s in pinned_first(sessions) {
        if s.deleted {
            // #3034: the slot stays reserved — never silently reused by a
            // later session — so the operator sees exactly which number is
            // now dead rather than having it vanish from the listing.
            println!("{}", format_tombstone_row(s.slot, use_color));
        } else {
            let startup = root.as_deref().and_then(|root| startup_tokens_for(root, s));
            println!("{}", format_ls_row(s, use_color, state_width, startup));
        }
    }
}

/// One row's stored turn-1 startup context, if a session recorded one (#7424).
///
/// Why: the reading is keyed by the CLAUDE session id — the id the statusline
/// render knows — and a managed record carries that id only once Claude Code
/// has reported it. A row with no captured id simply has no reading to show,
/// which is the same blank cell as a session whose first turn has not landed.
/// What: [`trusty_mpm::core::startup_context::read_startup_context`] against
/// the row's `claude_session_id`.
/// Test: `ls_row_renders_the_startup_context_column` covers the rendering; the
/// store's own round trip is `a_reading_round_trips_through_the_store`.
fn startup_tokens_for(root: &std::path::Path, s: &ManagedSessionSummary) -> Option<u64> {
    let id = s.claude_session_id.as_deref()?;
    trusty_mpm::core::startup_context::read_startup_context(root, id).map(|record| record.tokens)
}

/// The `START` cell — a session's turn-1 startup context, in thousands.
///
/// Why: the raw figure is five or six digits and the column exists to be
/// SCANNED down, not read precisely — `98k` beside `31k` says what a row of
/// `98214` beside `31007` makes the reader work for. `tm doctor`'s
/// `startup_context` row carries the exact numbers.
/// What: `None` renders as `-` (nothing recorded); otherwise the token count
/// divided by 1000, rounded to nearest, suffixed `k`. A reading under 500
/// tokens rounds to `0k` rather than to `-`, so "measured and tiny" stays
/// distinguishable from "not measured".
/// Test: `ls_row_renders_the_startup_context_column`,
/// `startup_cell_distinguishes_unmeasured_from_tiny`.
pub(crate) fn format_startup_cell(tokens: Option<u64>) -> String {
    match tokens {
        None => "-".to_string(),
        Some(tokens) => format!("{}k", (tokens + 500) / 1000),
    }
}

/// Width the `STATE` column needs so no row's annotation overflows it.
///
/// Why: `STATE` used to be a hardcoded `{:<14}`, but the column's rendered
/// value is the state PLUS any annotation — `attached [stale-assets]` is 23
/// chars, `stopped [assets ?]` is 18. Every row wider than 14 pushed `NAME`,
/// `TASK`, and `CREATED` right by the overflow, so a single annotated session
/// staggered the whole table. The width has to be measured across the rows
/// actually being printed, not guessed at compile time.
/// What: the longest [`row_state`] value among the non-tombstone rows, floored
/// at [`STATE_MIN_WIDTH`] so an all-plain listing keeps its historical shape.
/// Tombstone rows are excluded — they have no `STATE` cell at all.
/// Test: `state_column_width_absorbs_longest_annotation`,
/// `ls_table_columns_align_when_a_row_carries_an_annotation`.
pub(crate) fn state_column_width(sessions: &[ManagedSessionSummary]) -> usize {
    sessions
        .iter()
        .filter(|s| !s.deleted)
        .map(|s| row_state(s).chars().count())
        .max()
        .unwrap_or(0)
        .max(STATE_MIN_WIDTH)
}

/// The `STATE` cell for one live row, annotations included.
///
/// Why: the width pass and the render pass must agree exactly on the cell's
/// text, so both go through this one function rather than rebuilding it.
/// What: maps `attached` onto the base state, then delegates to
/// [`format_state_column`].
/// Test: `state_column_width_absorbs_longest_annotation`.
fn row_state(s: &ManagedSessionSummary) -> String {
    let base_state = if s.attached {
        "attached"
    } else {
        s.state.as_str()
    };
    let cell = format_state_column(
        base_state,
        s.unresumable,
        s.stale_assets,
        s.stale_assets_unchecked,
        // #6568: the daemon sends the whole reason; the row shows only that
        // there is one.
        s.auto_resume_parked.is_some(),
    );
    match kind_tag(s.kind) {
        Some(tag) => format!("{cell} [{tag}]"),
        None => cell,
    }
}

/// The STATE-cell tag of a protected record kind (#8942).
///
/// What: `architect` for the Architect, `architect-helper` for its poller or
/// collector, `protected` for a kind this build does not know; none for an
/// ordinary session or an older daemon that sends no kind.
/// Test: `session_table_pins_and_tags_the_architect_row`.
pub(crate) fn kind_tag(kind: Option<SessionKind>) -> Option<&'static str> {
    match kind? {
        SessionKind::Ordinary => None,
        SessionKind::Architect => Some("architect"),
        SessionKind::ArchitectAux => Some("architect-helper"),
        SessionKind::Unknown => Some("protected"),
    }
}

/// `sessions` with the live Architect rows first (#8942 design §4).
///
/// What: a stable reorder — the Architect, then its helpers and any other
/// protected kind, then everything else in its original order. A deleted row
/// is never pinned.
/// Test: `session_table_pins_and_tags_the_architect_row`.
pub(crate) fn pinned_first(sessions: &[ManagedSessionSummary]) -> Vec<&ManagedSessionSummary> {
    let rank = |s: &ManagedSessionSummary| match (s.deleted, s.kind) {
        (false, Some(SessionKind::Architect)) => 0,
        (false, Some(k)) if k.is_protected() => 1,
        _ => 2,
    };
    let mut ordered: Vec<&ManagedSessionSummary> = sessions.iter().collect();
    ordered.sort_by_key(|s| rank(s));
    ordered
}

/// Format one live `tm ls` row.
///
/// Why: extracted as a pure function so the column widths and the two colored
/// columns are unit-testable without capturing stdout — the same reason
/// [`format_state_column`] and [`format_tombstone_row`] are.
/// What: `NUM` (colored [`NUM_COLOR`]), id, state, `NAME` (truncated to 24,
/// colored [`NAME_COLOR`]), task (truncated to 30, or the `(interactive)`
/// placeholder when the session has none, #1841), short created-at, any
/// pending decision, why a relaunch did not resume the conversation, and why
/// the Architect's automatic restart failed (#14511). The STATE column appends
/// `[dead]` (#2595) when the
/// server-computed `unresumable` flag is set — the session's workspace no
/// longer exists anywhere on disk, so a resume would only ever fail and the
/// operator's remedy is `tm session rm`. It also appends `[stale-assets]`
/// (#2444) when `stale_assets` is set — remedy `tm sessions sync-assets <id>`
/// — or `[assets ?]` (#4322) when the daemon skipped the probe for that row
/// (`stopped` sessions), so the operator reads "undetermined" rather than
/// mistaking a missing marker for "assets fresh". An ATTACHED session
/// (live-tmux reconciled by the daemon) reads `attached` rather than the raw
/// `active`, so a session the operator is connected to is distinguishable from
/// a merely-running one.
/// `state_width` comes from [`state_column_width`] over the whole listing, so a
/// row whose annotation is longer than [`STATE_MIN_WIDTH`] widens the column for
/// every row instead of shoving its own `NAME`/`TASK`/`CREATED` out of line.
///
/// `startup_tokens` (#7424) is this session's recorded turn-1 startup context,
/// read by [`render_session_table`] from the per-session usage store and passed
/// in rather than read here, so every column this function renders stays a pure
/// function of its arguments. `None` — no reading recorded — renders as `-`.
///
/// #8506: a row whose [`session_color`] is not `Plain` is painted whole in that
/// color and drops the three column hues; only an unmapped state keeps them.
/// Test: `ls_rows_are_painted_whole_in_their_state_color`,
/// `ls_row_state_colors_never_reach_a_plain_table`,
/// `ls_row_colors_num_and_name_in_distinct_hues`,
/// `ls_row_colors_id_column_dimmed`, `ls_row_plain_when_color_disabled`,
/// `ls_row_alignment_matches_with_and_without_color`,
/// `ls_table_columns_align_when_a_row_carries_an_annotation`,
/// `ls_row_renders_the_startup_context_column`,
/// `ls_row_says_why_a_conversation_was_not_resumed_14511`,
/// `ls_row_says_why_the_architects_restart_failed_14511`,
/// `ls_row_says_a_worker_sandbox_is_not_enforcing_14843`.
pub(crate) fn format_ls_row(
    s: &ManagedSessionSummary,
    use_color: bool,
    state_width: usize,
    startup_tokens: Option<u64>,
) -> String {
    let task = s
        .task
        .as_deref()
        .map(|t| truncate(t, TASK_WIDTH))
        .unwrap_or_else(|| "(interactive)".to_string());
    let created = s
        .created_at
        .as_deref()
        .map(short_timestamp)
        .unwrap_or_default();
    let pending = s
        .pending_decision
        .as_deref()
        .map(|d| format!(" [pending: {d}]"))
        .unwrap_or_default();
    // #14511: last on the row, so a long reason widens no column.
    let lost = s
        .conversation_lost
        .as_deref()
        .map(|why| format!(" [conversation not resumed: {why}]"))
        .unwrap_or_default();
    // See #14843: a worker whose sandbox is not enforcing says so, never silently.
    let unsandboxed = s
        .sandbox_not_enforcing
        .as_deref()
        .map(|why| format!(" [sandbox not enforcing: {why}]"))
        .unwrap_or_default();
    // #14511: why the Architect's restart failed; the TASK column cuts it off.
    let failed = s
        .task
        .as_deref()
        .filter(|_| s.kind == Some(SessionKind::Architect))
        .and_then(|task| task.find(" [error: ").map(|at| &task[at..]))
        .unwrap_or_default();
    // #8506: a row whose state maps to a color is painted whole in it, one
    // escape pair around the finished row, so the padding inside stays exact.
    // The column hues apply only to a row with no state color — nested resets
    // would cut the row color off after the first colored column.
    let row_color = session_color(s);
    let column_color = use_color && row_color == StateColor::Plain;
    let row = format!(
        "{}  {}  {:<state_width$}  {}  {:<TASK_WIDTH$}  {:<STARTUP_WIDTH$}  {}{}{}{}{}",
        pad_visible(&s.slot.to_string(), NUM_WIDTH, NUM_COLOR, column_color),
        pad_visible(&s.id, ID_WIDTH, ID_COLOR, column_color),
        row_state(s),
        pad_visible(
            &truncate(&s.name, NAME_WIDTH),
            NAME_WIDTH,
            NAME_COLOR,
            column_color
        ),
        task,
        format_startup_cell(startup_tokens),
        created,
        pending,
        lost,
        failed,
        unsandboxed
    );
    colorize(&row, row_color, use_color)
}

/// Format the `-- deleted --` tombstone row for a deleted slot (issue #3034).
///
/// Why: extracted as a pure function — mirroring [`format_state_column`] — so
/// the exact tombstone row text is unit-testable without capturing stdout.
/// What: the slot number, padded to the live row's `NUM` column width so the
/// table stays aligned, then `-- deleted --`; the whole row is painted
/// [`DEAD_COLOR`] (#8506), the hue [`session_color`] gives a tombstone.
/// Test: `format_tombstone_row_shows_slot_and_placeholder`,
/// `ls_row_alignment_matches_with_and_without_color`,
/// `ls_rows_are_painted_whole_in_their_state_color`.
pub(crate) fn format_tombstone_row(slot: u32, use_color: bool) -> String {
    let row = format!("{:<NUM_WIDTH$}  -- deleted --", slot);
    colorize(&row, DEAD_COLOR, use_color)
}

/// Format the STATE column value for one `tm session ls` row (#2595, #2444).
///
/// Why: extracted as a pure function so the `[dead]`/`[stale-assets]` markers
/// are unit-testable without capturing stdout.
/// What: renders the base state (`deleted` → the `--deleted--` marker, #2012;
/// every other state verbatim), then appends `" [dead]"` when `unresumable` is
/// `true` (the session is `stopped`/`errored` with no workdir candidate left on
/// disk, so a resume is guaranteed to fail), and `" [stale-assets]"` when
/// `stale` (the summary's `stale_assets`) is `true`, or `" [assets ?]"` when
/// `unchecked` (the summary's `stale_assets_unchecked`) is `true` (#4322: the
/// daemon did not probe this row — the list path skips `stopped` sessions — so
/// staleness is UNDETERMINED, not known-fresh). The two asset markers are
/// mutually exclusive — an unprobed row has no verdict to report — so a stale
/// verdict always wins if both flags somehow arrive set. Markers can otherwise
/// appear together.
///
/// `" [resume-parked]"` (#6568) marks a session the supervisor has stopped
/// auto-resuming because its runtime kept dying within seconds of each resume.
/// Without it a parked row is indistinguishable from an ordinary `stopped` one,
/// and the difference is that nothing will ever revive this one. `tm session
/// status` prints the full reason; the row only has space for the fact.
/// Test: `format_state_column_appends_dead_marker`,
/// `format_state_column_appends_stale_assets_marker`,
/// `format_state_column_appends_unchecked_assets_marker`,
/// `format_state_column_appends_resume_parked_marker`,
/// `format_state_column_leaves_healthy_state_unchanged`,
/// `format_state_column_renders_deleted_marker`.
pub(crate) fn format_state_column(
    state: &str,
    unresumable: bool,
    stale: bool,
    unchecked: bool,
    resume_parked: bool,
) -> String {
    // A `deleted` record (soft-deleted via `tm sessions delete`) renders as the
    // `--deleted--` marker so the master list REFLECTS the deletion instead of
    // the row silently vanishing (#2012 marker).
    let mut out = if state == "deleted" {
        "--deleted--".to_string()
    } else {
        state.to_string()
    };
    if unresumable {
        out.push_str(" [dead]");
    }
    // #6568: nothing will auto-resume this row again until an operator does.
    if resume_parked {
        out.push_str(" [resume-parked]");
    }
    if stale {
        out.push_str(" [stale-assets]");
    } else if unchecked {
        out.push_str(" [assets ?]");
    }
    out
}

/// Truncate a string to at most `max` characters, appending `…` when cut.
///
/// Why: task descriptions can be arbitrarily long; the ls table needs a bounded
/// column width.
/// What: returns `&s[..max-1]…` when `s.chars().count() > max`, else `s`.
/// Test: `truncate_clips_and_appends_ellipsis`.
pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let end = s
            .char_indices()
            .nth(max.saturating_sub(1))
            .map(|(i, _)| i)
            .unwrap_or(s.len());
        format!("{}\u{2026}", &s[..end])
    }
}

/// Render an RFC-3339 timestamp as a short local-ish string (`YYYY-MM-DD HH:MM`).
///
/// Why: the full RFC-3339 value is too wide for a table column; a date+time
/// prefix is human-readable without truncating important information.
/// What: takes the first 16 characters of the timestamp string (`YYYY-MM-DDTHH:MM`),
/// replaces the `T` separator with a space, and returns the result. Falls back to
/// the raw string if it is shorter than 16 chars.
/// Test: `short_timestamp_formats_correctly`.
pub(crate) fn short_timestamp(s: &str) -> String {
    if s.len() >= 16 {
        s[..16].replace('T', " ")
    } else {
        s.to_string()
    }
}
