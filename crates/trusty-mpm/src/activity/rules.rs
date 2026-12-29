//! Fixed rules that read a session's state from its screen (#14600).
//!
//! Why: the supervisor sweeps every session each 30 s. A working session
//! changes its screen every sweep, so the hash cache in [`super::monitor`]
//! never helped there and each sweep paid for a model call. The owner ruled
//! that fleet polling runs without a model.
//! What: [`classify_screen`] tries one small check per state, in a fixed
//! order, and says `Unknown` when none matches. Pure text checks: no I/O, no
//! model, no state. The daemon's on-request check does not use this module.
//! Test: `rules_tests.rs`.

use super::cache::ActivityState;
use super::prompt::{
    clean_question, clean_rows, is_counted_agent, may_ask, open_dialog, open_menu, open_yes_no,
    without_agent_list,
};
use super::screen::{Frame, Program, filled, is_banner, is_rule, lines_of, opens_block};

/// What the rules read on one screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenVerdict {
    /// The state; `Unknown` when no rule matched.
    pub state: ActivityState,
    /// The cleaned question of a blocked screen, when one could be read.
    pub question: Option<String>,
}

impl From<ActivityState> for ScreenVerdict {
    fn from(state: ActivityState) -> Self {
        Self {
            state,
            question: None,
        }
    }
}

impl ScreenVerdict {
    fn blocked(question: Option<String>) -> Self {
        Self {
            state: ActivityState::BlockedOnPermission,
            question,
        }
    }
}

/// Read a session's state from its captured pane.
///
/// Why: see the module doc.
/// What: `None` for a blank capture. It counts as a failed capture, not as a
/// screen without a prompt: the caller changes neither flag nor count. Otherwise
/// the first match of: an open prompt where one can be live (under the input
/// box, or anywhere without a box), then, with an input box open, working,
/// errored, done, idle. A row under the box that may ask something, or a screen
/// with neither a box nor a known dialog, is `Unknown`.
/// Test: `rules_tests.rs`.
pub fn classify_screen(capture: &str) -> Option<ScreenVerdict> {
    let lines = lines_of(capture);
    filled(&lines).next()?;
    let frame = Frame::of(&lines);
    let live = frame.as_ref().map_or(lines.as_slice(), |f| f.below);
    let rest = without_agent_list(live);
    let live = rest.as_deref().unwrap_or(live);
    if let Some(menu) = open_menu(live) {
        // Under an open box, circles can also be an agent list that shows no
        // counter.
        if frame.is_some() && menu.is_circled() {
            return Some(ActivityState::Unknown.into());
        }
        // Any open menu waits for a person, one under an error or a
        // usage-limit message too.
        return Some(ScreenVerdict::blocked(menu.question()));
    }
    if let Some(row) = open_yes_no(live) {
        return Some(ScreenVerdict::blocked(clean_rows(live, row..row + 1)));
    }
    let Some(frame) = frame else {
        return Some(match open_dialog(live) {
            Some(dialog) => ScreenVerdict::blocked(dialog.question()),
            None => ActivityState::Unknown.into(),
        });
    };
    if may_ask(live) {
        return Some(ActivityState::Unknown.into());
    }
    Some(match frame.program {
        Program::Claude => claude_state(&frame).into(),
        Program::Tcode => tcode_verdict(&frame),
    })
}

/// The state of a Claude Code screen whose input box is open.
fn claude_state(frame: &Frame<'_>) -> ActivityState {
    let frame = &Frame {
        program: frame.program,
        above: without_command_output(frame.above),
        input: frame.input,
        below: frame.below,
    };
    if is_working(frame) || has_running_agent(frame.below) || has_background_count(frame) {
        ActivityState::Working
    } else if let Some(notice) = last_notice(frame.above) {
        let known = is_notice(&notice) || NOTICES.iter().any(|n| notice.starts_with(n));
        if known || offers_retry(frame.input) {
            ActivityState::Errored
        } else if has_finished_row(frame.above) {
            // Claude Code draws no finished row after a turn that failed, so
            // the notice reports something else, such as a failed hook.
            ActivityState::Done
        } else {
            // A notice with an unknown text may report an error or not.
            ActivityState::Unknown
        }
    } else if ends_in_error(frame.above) {
        ActivityState::Errored
    } else if has_ended_turn(frame.above) {
        ActivityState::Done
    } else {
        // An open box and no reply on the screen: nothing was asked yet.
        ActivityState::Idle
    }
}

/// The transcript without the output of slash commands at its end (#14600).
///
/// Why: such output is no turn, so the turn above it decides.
/// Screen element: `❯ /theme` with its `⎿` rows. A block with a status row, an
/// error or `Interrupted` belongs to a command that started a turn.
/// Test: `the_output_of_a_slash_command_is_no_turn`.
fn without_command_output(mut above: &[String]) -> &[String] {
    while let Some(at) = above.iter().rposition(|r| opens_block(r)) {
        let block = &above[at..];
        let output: Vec<&str> = block
            .iter()
            .filter_map(|r| r.trim_start().strip_prefix('⎿'))
            .map(str::trim_start)
            .collect();
        let of_a_turn = |t: &&str| t.starts_with("Interrupted") || is_notice(t);
        if !is_slash_command(&block[0])
            || output.is_empty()
            || output.iter().any(of_a_turn)
            || block.iter().any(|r| status_text(r).is_some())
        {
            break;
        }
        above = &above[..at];
    }
    above
}

/// Whether a row is a sent slash command: `❯ /model opus`, not `❯ /srv/a.txt`.
fn is_slash_command(row: &str) -> bool {
    row.strip_prefix("❯ /")
        .and_then(|t| t.split_whitespace().next())
        .is_some_and(|name| {
            name.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':'))
        })
}

// ── Working ──────────────────────────────────────────────────────────────────

/// The text of a turn's status row: a spinner glyph in column 0, then a space.
/// Transcript text is indented, so a quoted status row does not match.
fn status_text(row: &str) -> Option<&str> {
    row.strip_prefix(['✻', '✽', '✶', '✳', '✢', '✺', '·', '*'])?
        .strip_prefix(' ')
}

/// The status row of the last turn: the lowest one, with no later block. A row
/// that wraps goes on until a blank row or a `⎿` row.
fn last_status(above: &[String]) -> Option<String> {
    let at = above
        .iter()
        .rposition(|r| opens_block(r) || status_text(r).is_some())?;
    let mut text = status_text(&above[at])?.to_owned();
    for row in above[at + 1..].iter().map(|r| r.trim()) {
        if row.is_empty() || row.starts_with('⎿') {
            break;
        }
        text.push(' ');
        text.push_str(row);
    }
    Some(text)
}

/// Whether a status row reports a finished turn: `Cooked for 41s · done …`.
fn is_finished(status: &str) -> bool {
    let mut words = status.split_whitespace();
    let verb = words.next();
    verb != Some("Waiting")
        && words.next() == Some("for")
        && words
            .next()
            .is_some_and(|w| w.starts_with(|c: char| c.is_ascii_digit()))
}

/// A turn is running.
///
/// Screen element: `esc to interrupt` in the footer under the box; or the
/// status row above it with its `…` (`Deliberating… (11s · …)`), with the next
/// try of a failed request (`… · retrying in 2s · attempt 4/10`), or with
/// `Waiting for 2 background agents to finish`.
fn is_working(frame: &Frame<'_>) -> bool {
    filled(frame.below).any(|r| r.contains("esc to interrupt"))
        || last_status(frame.above).is_some_and(|s| {
            !is_finished(&s)
                && (s.contains('…')
                    || s.contains(" · retrying")
                    || s.contains(" · will retry in ")
                    || (s.starts_with("Waiting for ") && s.contains(" to finish")))
        })
}

/// What Claude Code 2.1.358 counts in its footer, in the singular.
const BACKGROUND_KINDS: [&str; 7] = [
    "shell",
    "monitor",
    "Artifact comment monitor",
    "MCP task",
    "background agent",
    "background dynamic workflow",
    "cloud dynamic workflow",
];

/// Background work of the session still runs after the turn (#14600).
///
/// Screen element: the end of the finished status row (`Cooked for 1s · done
/// 10:24 PM · 1 shell still running`), or a count of its own in Claude Code's
/// footer row, which starts with the mode (`⏸ manual mode on · 1 shell · …`).
/// The footer count of other sessions, `← 9 agents`, is not one.
/// Both are gone when the last one has ended.
/// Test: `a_running_shell_or_monitor_is_working_after_a_finished_turn`,
/// `a_footer_count_of_mixed_kinds_is_working`.
fn has_background_count(frame: &Frame<'_>) -> bool {
    let counts = |part: &str| part.starts_with(|c: char| c.is_ascii_digit());
    let is_count = |part: &str| {
        part.split(", ").all(|one| {
            one.split_once(' ').is_some_and(|(n, kind)| {
                let kind = kind.strip_suffix('s').unwrap_or(kind);
                n.parse::<usize>().is_ok() && BACKGROUND_KINDS.contains(&kind)
            })
        })
    };
    last_status(frame.above).is_some_and(|s| {
        is_finished(&s)
            && s.rsplit(" · ")
                .next()
                .is_some_and(|end| counts(end) && end.ends_with(" still running"))
    }) || filled(frame.below).any(|r| {
        r.trim_start().starts_with(['⏸', '⏵']) && r.split(" · ").any(|p| is_count(p.trim()))
    })
}

/// A background agent is running.
///
/// Screen element: a `◯` row of the agent list under the box, with its token
/// counter (`◯ engineer  Reading…  2m 47s · ↓ 215.2k tokens`).
fn has_running_agent(below: &[String]) -> bool {
    filled(below).any(|r| is_counted_agent(r) && r.contains('◯'))
}

// ── Errored ──────────────────────────────────────────────────────────────────

/// How Claude Code starts a notice that ended the turn.
const ERROR_NOTICES: [&str; 7] = [
    "API Error: ",
    "API Error (",
    "Credit balance is too low",
    "Invalid API key",
    "Please run /login",
    "OAuth token has expired",
    "Prompt is too long",
];

/// More texts of a `∷` notice. A reply can start with the same words, so they
/// count in a notice only.
const NOTICES: [&str; 2] = ["Login expired", "There's an issue with the selected model"];

/// Whether the empty input box offers to try again, as it does after a turn that
/// ended in an error: `❯ Send a message to try again`.
fn offers_retry(input: &[String]) -> bool {
    input.first().is_some_and(|r| {
        let text = r.trim_start_matches('❯').trim_start();
        text.starts_with("Send a message to try")
    })
}

/// The text of the notice that ended the last turn, its rows joined.
///
/// Screen element: the last transcript block starts with `∷`, which Claude Code
/// draws for its own notices (`∷ API Error: Connection refused …`). Replies,
/// tool output and quoted text never have it in column 0.
fn last_notice(above: &[String]) -> Option<String> {
    let rows: Vec<&str> = filled(above).filter(|r| status_text(r).is_none()).collect();
    let head = rows.iter().rposition(|r| opens_block(r))?;
    rows[head].strip_prefix('∷')?;
    let text: Vec<&str> = rows[head..].iter().map(|r| r.trim()).collect();
    let text = text.join(" ").replace('’', "'");
    Some(text.trim_start_matches('∷').trim_start().to_owned())
}

/// Most rows a notice takes; a longer block is a reply that quotes one.
const NOTICE_ROWS: usize = 4;

/// Whether `text` starts as an error or usage-limit notice does.
fn is_notice(text: &str) -> bool {
    ERROR_NOTICES.iter().any(|n| text.starts_with(n)) || is_limit_notice(text)
}

/// `You've hit your limit · resets 2pm`, `Claude usage limit reached. Your
/// limit will reset at 5pm.`
fn is_limit_notice(text: &str) -> bool {
    let text = text.replace('’', "'").to_ascii_lowercase();
    let hit = text.starts_with("you've hit your") && text.contains("limit");
    let reached = ["claude usage", "claude ai usage", "usage", "5-hour"]
        .iter()
        .any(|p| text.starts_with(&format!("{p} limit reached")));
    (hit || reached) && text.contains("reset")
}

/// The last turn ended in an error or at the usage limit.
///
/// Screen element: the last transcript block is the notice itself (`⏺ API
/// Error: …`; newer versions: [`last_notice`]), or the notice is that block's last `⎿` row. The only `⎿` row of
/// a tool call or a `!` command is its output, so a notice there is quoted.
fn ends_in_error(above: &[String]) -> bool {
    let rows: Vec<&str> = filled(above).filter(|r| status_text(r).is_none()).collect();
    let Some(head) = rows.iter().rposition(|r| opens_block(r)) else {
        return false;
    };
    let block = &rows[head..];
    if let Some(text) = block[0].strip_prefix(['⏺', '●'])
        && is_notice(text.trim_start())
    {
        return block.len() <= NOTICE_ROWS;
    }
    let results: Vec<usize> = (1..block.len())
        .filter(|i| block[*i].trim_start().starts_with('⎿'))
        .collect();
    let Some(last) = results.last() else {
        return false;
    };
    let text = block[*last].trim_start().trim_start_matches('⎿');
    let own_output = results.len() == 1 && is_command(block[0]);
    !own_output && block.len() - last <= NOTICE_ROWS && is_notice(text.trim_start())
}

/// Whether a block is a tool call (`⏺ Bash(…)`) or a `!` command.
fn is_command(head: &str) -> bool {
    if head.starts_with('!') {
        return true;
    }
    head.strip_prefix(['⏺', '●'])
        .and_then(|t| t.trim_start().split_once('('))
        .is_some_and(|(name, args)| !name.contains(' ') || args.starts_with("MCP)"))
}

// ── Done ─────────────────────────────────────────────────────────────────────

/// The finished status row of the last turn: `✻ Cooked for 41s · done …`.
fn has_finished_row(above: &[String]) -> bool {
    last_status(above).is_some_and(|s| is_finished(&s))
}

/// The last turn has ended.
///
/// Screen element: the finished status row (`✻ Cooked for 41s · done …`), a
/// `⏺` block that is the last one on the screen, or the row of a turn that the
/// person cancelled under the last prompt (`⎿  Interrupted · What should …`).
fn has_ended_turn(above: &[String]) -> bool {
    let rows: Vec<&str> = filled(above).collect();
    has_finished_row(above)
        || rows.iter().rposition(|r| opens_block(r)).is_some_and(|at| {
            rows[at].starts_with(['⏺', '●'])
                || rows[at..].iter().any(|r| {
                    r.trim_start()
                        .strip_prefix('⎿')
                        .is_some_and(|t| t.trim_start().starts_with("Interrupted"))
                })
        })
}

// ── tcode ────────────────────────────────────────────────────────────────────

/// The state of a `tcode` TUI screen.
///
/// Screen element, from `trusty-code-tui`: an open permission panel
/// ([`tcode_permission`]); `[thinking...]` or `[cancelling...]` at the right of
/// the input row, its `Ctrl-C to cancel` hint, or the live turn row, which
/// stays when a long draft hides the first two; else nothing runs, and
/// [`tcode_at_rest`] reads the end of the transcript.
fn tcode_verdict(frame: &Frame<'_>) -> ScreenVerdict {
    if let Some(header) = tcode_permission(frame.above) {
        return ScreenVerdict::blocked(clean_question(header));
    }
    let busy = frame.input.iter().any(|r| {
        r.ends_with("[thinking...]")
            || r.ends_with("[cancelling...]")
            || r.contains("> Ctrl-C to cancel")
    });
    if busy || has_live_row(frame.above) {
        ActivityState::Working.into()
    } else {
        tcode_at_rest(frame.above).into()
    }
}

/// Whether `tcode` shows a running turn right above the box: `» <step> · 00:07`,
/// then the `Queue a message` row and the indented queue
/// (`widgets/turn_rows.rs`).
fn has_live_row(above: &[String]) -> bool {
    let mut rows = filled(above).rev().skip_while(|r| r.starts_with("  "));
    rows.next()
        .is_some_and(|r| r.starts_with("Queue a message"))
        && rows.next().is_some_and(|r| r.starts_with("» "))
}

/// The state of a `tcode` session in which no turn runs.
///
/// Why: a failure must never read as done or idle, and its text can be anything
/// (#14600).
/// What: from the last row up to the last reply or prompt. `tcode` writes
/// `⏺ tcode · ` before a reply and only `⏺ ` before the text that ends a failed
/// turn (`widgets/scrollback.rs`), so a block without the label is an error,
/// unless it is a tool group. `/help` and its list are no turn. An unknown
/// `[tcode]` notice, a cancel without its end, or a transcript with its last
/// block out of view, is `Unknown`.
/// Test: `a_failed_tcode_turn_is_errored_whatever_its_text`,
/// `an_unknown_tcode_notice_is_unknown`, `known_tcode_rows_after_a_turn_are_done`,
/// `tcode_help_is_no_turn`.
fn tcode_at_rest(above: &[String]) -> ActivityState {
    let (mut unknown, mut done, mut complete, mut cancelled) = (false, false, false, false);
    for row in filled(above).rev() {
        if let Some(notice) = row.strip_prefix("[tcode] ") {
            let connected = notice.starts_with("connected to ");
            complete |= connected;
            // A cancelled turn has ended.
            cancelled |= notice == "cancelled";
            done |= cancelled;
            let cancel = notice == "cancelled"
                || notice == "cancelling…"
                || notice.starts_with("still cancelling");
            unknown |= !(connected
                || (cancel && cancelled)
                || notice.starts_with("permission: ")
                || notice.starts_with("Available commands:"));
        } else if is_tool_group(row) {
            done = true;
        } else if row.starts_with('⏺') {
            if !row.starts_with("⏺ tcode ·") {
                return ActivityState::Errored;
            }
            (done, complete) = (true, true);
            break;
        } else if row == "❯ /help" {
            complete = true;
        } else if row.starts_with('❯') || is_banner(row) {
            complete = true;
            break;
        }
    }
    if unknown || !complete {
        ActivityState::Unknown
    } else if done {
        ActivityState::Done
    } else {
        ActivityState::Idle
    }
}

/// Whether `row` is a `tcode` tool group: `⏺ Ran 4 commands (1 failed)`, or
/// `Running` (`turn_view/model.rs`). Other words after the count are a reply.
fn is_tool_group(row: &str) -> bool {
    let mut words = row.split_whitespace();
    words.next() == Some("⏺")
        && matches!(words.next(), Some("Ran" | "Running"))
        && words.next().is_some_and(|n| n.parse::<usize>().is_ok())
        && matches!(words.next(), Some("command" | "commands"))
        && words.next().is_none_or(|w| w.starts_with('('))
}

/// The text of an open `tcode` permission panel: `<agent> wants to run <tool>`.
///
/// Screen element: the `⏸ permission` row, the `[y] allow once` key row at
/// most three rows under it, and then only the live turn row (`» …`) and the
/// queue, which `tcode` draws between the panel and the box. A rule or a later
/// transcript row under the keys means that the panel is old scrollback.
fn tcode_permission(above: &[String]) -> Option<&str> {
    let rows: Vec<&str> = filled(above).collect();
    let keys = rows
        .iter()
        .rposition(|r| r.trim_start().starts_with("[y] allow once"))?;
    let under = &rows[keys + 1..];
    let later = |r: &&str| is_rule(r) || opens_block(r) || r.starts_with("[tcode]");
    if under.first().is_some_and(|r| !r.starts_with("» ")) || under.iter().any(later) {
        return None;
    }
    rows[keys.saturating_sub(3)..keys]
        .iter()
        .find_map(|r| r.strip_prefix("⏸ permission "))
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
