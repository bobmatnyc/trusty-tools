//! One test per screen state, and the quoted-text cases (#14600, A2/A3).
//!
//! Each screen names its source. `REAL` screens are captures with names, paths
//! and conversation text replaced and the layout kept. `BUILT` screens are
//! made by hand from a layout described elsewhere; each one still needs a real
//! capture.
//! Test: this file IS the test module.

use super::*;
use crate::activity::prompt::QUESTION_MAX_CHARS;

const RULE: &str = "────────────────────────────────────────────────────────────";
const NAMED_RULE: &str = "───────────────────────────────────────────── my-session ─";
const BYPASS: &str = "  ⏵⏵ bypass permissions on (shift+tab to cycle) · ← 9 agents";

/// `body` above an open, empty input box, with `footer` rows under it.
fn boxed(body: &str, footer: &str) -> String {
    format!("{body}\n\n{NAMED_RULE}\n❯ \n{RULE}\n  TM 2.0.2 ● | example/project\n{footer}\n")
}

fn read(screen: &str) -> ScreenVerdict {
    classify_screen(screen).expect("a screen with text")
}

fn state(screen: &str) -> ActivityState {
    read(screen).state
}

/// Asserts a blocked screen and returns its question.
fn question(screen: &str) -> Option<String> {
    let verdict = read(screen);
    assert_eq!(verdict.state, ActivityState::BlockedOnPermission);
    verdict.question
}

/// BUILT, from the dialog in `trusty-architect/tests/wake_send_path.rs`.
const PERMISSION: &str = "⏺ Bash(rm -rf build/)

────────────────────────────────────────────────────────────
 Bash command · from the local-ops agent

   rm -rf build/
   Remove the build dir

 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don't ask again for rm commands in this project
   3. No, and tell Claude what to do differently (esc)

 Esc to cancel · Tab to amend
";

/// BUILT, from the question box in `trusty-architect/tests/classify_ported.rs`.
const CHOICE: &str = "⏺ I need a decision.
────────────────────────────────────────────────────────────
 ☐ Cache  ✔ Submit  →

Keep the cache?

❯ 1. Keep (Recommended)
     Faster builds
  2. Drop
  3. Type something.
────────────────────────────────────────────────────────────
  4. Chat about this

Enter to select · ↑/↓ to navigate · Esc to cancel
";

// ── Blocked ──────────────────────────────────────────────────────────────────

#[test]
fn permission_dialog_is_blocked_with_its_question() {
    assert_eq!(
        question(PERMISSION).as_deref(),
        Some("Do you want to proceed?")
    );
    // The marker may stand on a later option.
    let moved = PERMISSION
        .replace(" ❯ 1. Yes", "   1. Yes")
        .replace("   3. No", " ❯ 3. No");
    assert_eq!(question(&moved).as_deref(), Some("Do you want to proceed?"));
    // The agent list may stay under the dialog.
    let agents = format!("{PERMISSION}\n  ⏺ main\n  ◯ engineer  Reading…  2m 47s · ↓ 2k tokens\n");
    assert!(question(&agents).is_some());
}

/// BUILT, from the `[Y/n]` lines in `control/activity_tests.rs`.
#[test]
fn yes_no_prompt_is_blocked_only_while_it_is_the_last_row() {
    let ask = "Removing 3 files\nDo you want to continue? [Y/n]:";
    assert_eq!(
        question(ask).as_deref(),
        Some("Do you want to continue? [Y/n]:")
    );
    assert!(question("Overwrite the lock file (yes/no)?").is_some());
    let answered = format!("{ask} y\nremoved\nuser@host dir % ");
    assert_eq!(state(&answered), ActivityState::Unknown);
}

#[test]
fn numbered_choice_is_blocked_with_its_question() {
    assert_eq!(question(CHOICE).as_deref(), Some("Keep the cache?"));
}

/// An old input box higher in the capture does not hide a dialog under it.
#[test]
fn a_dialog_under_an_old_input_box_is_blocked() {
    let screen = boxed("⏺ Earlier.", BYPASS) + PERMISSION;
    assert!(question(&screen).is_some());
}

// ── Working ──────────────────────────────────────────────────────────────────

/// REAL: this project's own `tm-dogfood` pane, 2026-12-28, during a turn.
#[test]
fn running_turn_is_working() {
    let body = "⏺ Bash(git diff --stat)
  ⎿  diff --git a/Cargo.lock b/Cargo.lock
     … +25 lines (ctrl+o to expand)

✻ Doing… (28s · ↓ 3.0k tokens)
  ⎿  Tip: tm launch — start a configured claude session for this project";
    let footer = "  ⏵⏵ bypass permissions on · /tasks to see subagents · esc to interrupt · ← 9…";
    assert_eq!(state(&boxed(body, footer)), ActivityState::Working);
    // Each element is enough alone.
    assert_eq!(state(&boxed(body, BYPASS)), ActivityState::Working);
    assert_eq!(state(&boxed("⏺ Hi.", footer)), ActivityState::Working);
}

/// REAL: the same pane between turns, with two agents at work.
#[test]
fn background_agents_are_working() {
    let body = "  Dashboard: local · tail";
    let footer = "  ⏵⏵ bypass permissions on (shift+tab to cycle) · ← 9 agents · ↓ to manage

  ⏺ main
  ◯ rust-engineer  Writing a scratch file             9m 12s · ↓ 345.7k tokens
  ◯ rust-engineer  Reading tests.rs                   2m 47s · ↓ 215.2k tokens";
    assert_eq!(state(&boxed(body, footer)), ActivityState::Working);
}

/// BUILT, from the waiting row in `trusty-architect/tests/classify_ported.rs`.
#[test]
fn waiting_for_agents_is_working_until_the_turn_ends() {
    let wait = "⏺ x\n✻ Waiting for 2 background agents to finish";
    assert_eq!(state(&boxed(wait, BYPASS)), ActivityState::Working);
    let ended = format!("{wait}\n\n✻ Brewed for 42s · done 1:13 AM");
    assert_eq!(state(&boxed(&ended, BYPASS)), ActivityState::Done);
}

// ── Errored ──────────────────────────────────────────────────────────────────

/// BUILT, from Claude Code's documented error messages.
#[test]
fn api_error_is_errored() {
    for body in [
        "❯ go on\n\n⏺ API Error: Request timed out.",
        "❯ go on\n  ⎿  API Error: 529 Overloaded",
        "⏺ Bash(ls)\n  ⎿  src\n  ⎿  API Error: Connection error.",
        "❯ hi\n  ⎿  Invalid API key · Please run /login",
        "❯ go on\n\n⏺ API Error: 500 Internal server error\n\n✻ Baked for 2m 3s",
    ] {
        assert_eq!(
            state(&boxed(body, BYPASS)),
            ActivityState::Errored,
            "{body}"
        );
    }
}

/// BUILT, from the limit rows in `trusty-architect/tests/parity_window5.rs`;
/// the menu from Claude Code's limit options.
#[test]
fn usage_limit_is_errored() {
    for body in [
        "❯ go\n  ⎿  Claude usage limit reached. Your limit will reset at 5pm.",
        "❯ go\n  ⎿  You've hit your limit · resets 2pm",
        "⏺ You’ve hit your weekly limit · resets Mon 9am",
    ] {
        assert_eq!(
            state(&boxed(body, BYPASS)),
            ActivityState::Errored,
            "{body}"
        );
    }
    let menu = format!(
        "{RULE}\n What do you want to do?\n\n ❯ 1. Stop and wait for limit to reset\n   \
         2. Upgrade your plan\n\n Enter to confirm · Esc to cancel\n"
    );
    assert_eq!(state(&menu), ActivityState::Errored);
}

// ── Done and idle ────────────────────────────────────────────────────────────

/// REAL: `trusty-architect/tests/fixtures/idle-pane-labeled-rule.txt`, a pane
/// after a finished turn, cut to its last rows; the box holds a suggestion.
#[test]
fn finished_turn_is_done() {
    let screen = format!(
        "\u{1b}[38;5;114m⏺\u{1b}[39m \u{1b}[1mBash\u{1b}[0m(sleep 40; tmux capture-pane -p -…)
\u{1b}[38;5;246m  ⎿  Running in the background (↓ to manage)\u{1b}[39m

\u{1b}[38;5;231m⏺\u{1b}[39m The second change fixes a mislabeled log message.

  \u{1b}[1mOpen\u{1b}[0m \u{1b}[1mquestions:\u{1b}[0m 0 for you.

\u{1b}[38;5;246m✻\u{1b}[39m \u{1b}[38;5;246mChurned for 1m 0s · done 9:00 AM\u{1b}[39m · 1 shell, 2 monitors still running

\u{1b}[38;5;244m{RULE} 1-01/2026 ─
\u{1b}[39m❯ \u{1b}[2mStatus of project?\u{1b}[0m
\u{1b}[38;5;244m{RULE}
\u{1b}[39m  TM 1.7.8 ● | example/project | ⏳10% 📅20%
  \u{1b}[38;5;211m⏵⏵ bypass permissions on\u{1b}[39m · 1 shell, 2 monitors · ← 3 agents
"
    );
    assert_eq!(state(&screen), ActivityState::Done);
}

/// BUILT: a short turn shows no finished row, only the reply.
#[test]
fn reply_without_a_status_row_is_done() {
    assert_eq!(
        state(&boxed("❯ hello\n\n⏺ Hello. What next?", BYPASS)),
        ActivityState::Done
    );
}

/// BUILT, from Claude Code's start and `/clear` screens.
#[test]
fn open_box_without_a_reply_is_idle() {
    for body in [
        " ▐▛███▜▌   Claude Code v2.0.0\n▝▜█████▛▘  Opus · Claude Max",
        "❯ /clear\n  ⎿  (no content)",
    ] {
        assert_eq!(state(&boxed(body, BYPASS)), ActivityState::Idle, "{body}");
    }
}

// ── A3: quoted text ──────────────────────────────────────────────────────────

/// `text` as a reply or a tool result shows it: indented under a block.
fn quoted(head: &str, text: &str) -> String {
    let rows: String = text.lines().map(|l| format!("  {l}\n")).collect();
    boxed(&format!("{head}\n{rows}"), BYPASS)
}

#[test]
fn a_quoted_prompt_is_not_blocked() {
    for text in [PERMISSION, CHOICE, "Do you want to continue? [Y/n]"] {
        for head in ["⏺ The dialog said:", "⏺ Bash(cat dialog.txt)"] {
            assert_eq!(state(&quoted(head, text)), ActivityState::Done, "{text}");
        }
        // Not even unindented, above an open box.
        let raw = boxed(text, BYPASS);
        assert_ne!(state(&raw), ActivityState::BlockedOnPermission, "{text}");
        // In a plain shell the next shell prompt follows it.
        let shell = format!("user@host dir % cat dialog.txt\n{text}\nuser@host dir %");
        assert_eq!(state(&shell), ActivityState::Unknown, "{text}");
    }
}

#[test]
fn a_quoted_error_is_not_errored() {
    for body in [
        "⏺ Bash(tail server.log)\n  ⎿  API Error: 500 Internal server error",
        "! tail server.log\n  ⎿  You've hit your limit · resets 2pm",
        "⏺ The log holds this line:\n\n  API Error: 529 Overloaded\n\n  I will retry.",
        "⏺ Both agents died at the account's usage limit.",
        "⏺ API Error handling is in place now.",
    ] {
        assert_ne!(
            state(&boxed(body, BYPASS)),
            ActivityState::Errored,
            "{body}"
        );
    }
}

#[test]
fn a_quoted_status_row_is_not_working() {
    let body = "⏺ The pane showed:\n\n  ✻ Doing… (28s · esc to interrupt)";
    assert_eq!(state(&boxed(body, BYPASS)), ActivityState::Done);
}

// ── Unknown ──────────────────────────────────────────────────────────────────

#[test]
fn a_blank_capture_is_no_verdict() {
    for blank in ["", "\n  \n", "\u{1b}[2J\u{1b}[0m\n"] {
        assert_eq!(classify_screen(blank), None, "{blank:?}");
    }
}

/// A dialog the menu rule does not know must not read as an idle screen, with
/// an old input box above it or without one.
#[test]
fn an_unknown_dialog_is_unknown() {
    let dialog = " Allow the tool?\n ❯ Allow\n   Deny\n";
    assert_eq!(state(dialog), ActivityState::Unknown);
    let under_box = boxed("⏺ Earlier.", BYPASS) + dialog;
    assert_eq!(state(&under_box), ActivityState::Unknown);
    assert_eq!(state("user@host dir % "), ActivityState::Unknown);
}

// ── tcode ────────────────────────────────────────────────────────────────────

/// BUILT, from the widgets in `trusty-code-tui` (`permission_prompt.rs`,
/// `turn_rows.rs`, `input_composer.rs`, `layout.rs`).
#[test]
fn tcode_screens_read_blocked_working_and_idle() {
    let screen = |panel: &str, input: &str| {
        format!("⏺ Read 2 files\n{panel}{RULE}\ntcode> {input}\n{RULE}\nopenrouter:model · demo\n")
    };
    let panel = "⏸ permission python-engineer wants to run bash\n  rm -rf build\n  \
                 matched rule: ask\n  [y] allow once   [a] allow for session   [n/Esc] deny\n";
    let live = "» bash: rm -rf build · 00:04\nQueue\n";
    let busy = "Ctrl-C to cancel                    [thinking...]";
    assert_eq!(
        question(&screen(&format!("{panel}{live}"), busy)).as_deref(),
        Some("python-engineer wants to run bash")
    );
    assert_eq!(state(&screen(live, busy)), ActivityState::Working);
    let idle = "Ask anything, or /help for commands";
    assert_eq!(state(&screen("", idle)), ActivityState::Idle);
    let quoted = format!("{panel}That was the panel.\n");
    assert_eq!(state(&screen(&quoted, idle)), ActivityState::Idle);
}

// ── A9: the question text ────────────────────────────────────────────────────

#[test]
fn a_question_is_cleaned_redacted_and_cut() {
    let token = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
    // The token crosses the cut, so a cut before the redaction would leak it.
    let raw = format!("{} {token}?", "a".repeat(QUESTION_MAX_CHARS - 20));
    let cut = clean_question(&raw).expect("text");
    assert_eq!(cut.chars().count(), QUESTION_MAX_CHARS);
    assert!(!cut.contains("ghp_"), "{cut}");

    let dirty = "\u{1b}[1mRun\u{1b}[0m\n\tit\u{8}\u{202e} now?";
    assert_eq!(clean_question(dirty).as_deref(), Some("Run it now?"));
    assert_eq!(clean_question(" \u{1b}[0m ──── ? "), None);
}

/// A dialog with no readable text above its options is still blocked.
#[test]
fn a_menu_without_a_question_is_blocked_without_one() {
    let screen = format!("{RULE}\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n");
    assert_eq!(question(&screen), None);
}
