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

/// BUILT: the option texts are in
/// `docs/design/trusty-code/tui/screen-inventory.md` section 4. The footer is
/// from memory, so other footers, and none, must read the same.
#[test]
fn a_plan_approval_is_blocked_whatever_its_footer() {
    for footer in [
        " ctrl-g to edit in Vim · ~/.claude/plans/x.md",
        " ctrl+g to edit plan",
        " Plan file: ~/.claude/plans/x.md",
        "",
    ] {
        let plan = format!(
            "{RULE}\n Ready to code?\n\n Claude has written up a plan and is ready to execute. \
             Would you like to proceed?\n\n ❯ 1. Yes, and use auto mode\n   2. Yes, manually \
             approve edits\n   3. No, keep planning\n\n{footer}\n"
        );
        for screen in [plan.clone(), boxed("⏺ Earlier.", BYPASS) + &plan] {
            let asked = question(&screen).expect("a question");
            assert!(asked.ends_with("Would you like to proceed?"), "{asked}");
        }
    }
}

/// BUILT: a menu without numbers, and one in a pane so narrow that the key
/// hints wrap.
#[test]
fn other_open_menus_are_blocked() {
    for screen in [
        " Allow the tool?\n ❯ Allow\n   Deny\n",
        "Pick a model\n\n❯ Large\n  Small\n\nEnter to select · Esc to cancel\n",
        " Go on?\n ❯ 1. Yes\n   2. No, and tell\n      Claude why\n\n Esc to cancel · Tab to\n amend\n",
    ] {
        assert!(question(screen).is_some(), "{screen}");
    }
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

/// BUILT, from memory of the agent list; the layout of a selected row still
/// needs a capture. Someone who browses the list is not asked anything, so the
/// rest of the screen decides.
#[test]
fn a_selected_row_of_the_agent_list_is_not_a_menu() {
    let footer = "  ? for shortcuts · ← 2 agents\n\n";
    let main_selected = "  ❯ ⏺ main\n    ◯ engineer  Reading 2m · ↓ 2k tokens";
    let agent_selected = "    ⏺ main\n  ❯ ◯ engineer  Reading 2m · ↓ 2k tokens";
    for list in [main_selected, agent_selected] {
        for hints in ["", "\n\n  Enter to view · x to stop"] {
            let screen = boxed("⏺ Hi.", &format!("{footer}{list}{hints}"));
            assert_eq!(state(&screen), ActivityState::Working, "{screen}");
        }
        // A dialog above the list still waits.
        assert!(question(&format!("{PERMISSION}\n{list}\n")).is_some());
    }
    let finished = |mark: &str| {
        let list = format!("{footer}  {mark} ⏺ main\n    ◯ engineer  Finished");
        state(&boxed("⏺ Hi.", &list))
    };
    assert_eq!(finished(" "), ActivityState::Done);
    // A selected row and no token counter: it can also be a choice of circles.
    assert_eq!(finished("❯"), ActivityState::Unknown);
}

/// BUILT, from memory of questions with several choices to tick; each layout
/// still needs a capture.
#[test]
fn a_question_with_circles_to_tick_is_blocked() {
    let wide = " Which checks shall run?\n\n ❯ ◯ Unit tests\n      The fast ones\n   ◉ Lint\n   \
                ◯ Format\n\n Space to toggle · Enter to confirm\n";
    let narrow = " Which checks\n shall run?\n\n ❯ ◯ Unit tests and\n     doc tests\n   ◯ Lint \
                  and\n     format\n\n Space to toggle ·\n Enter to confirm\n";
    let branches = " Which branch?\n\n ❯ ⏺ main\n   ◯ develop\n\n Enter to confirm\n";
    let bare = " Which branch?\n\n   ⏺ main\n ❯ ◯ develop\n";
    let screens = [
        wide.to_owned(),
        narrow.to_owned(),
        branches.to_owned(),
        bare.to_owned(),
        // Numbers before the circles, and after them.
        wide.replace("❯ ◯", "❯ 1. ◯")
            .replace("  ◉", "  2. ◉")
            .replace("  ◯ F", "  3. ◯ F"),
        narrow.replace("❯ ◯", "❯ 1. ◯").replace("  ◯ L", "  2. ◯ L"),
        wide.replace("◯ U", "◯ 1. U")
            .replace("◉ L", "◉ 2. L")
            .replace("◯ F", "◯ 3. F"),
        narrow.replace("◯ U", "◯ 1. U").replace("◯ L", "◯ 2. L"),
    ];
    for menu in screens {
        let dialog = format!("{RULE}\n{menu}");
        for screen in [menu.clone(), boxed("⏺ Earlier.", BYPASS) + &dialog, dialog] {
            let asked = question(&screen).unwrap_or_default();
            assert!(asked.starts_with("Which"), "{asked}\n{screen}");
        }
        // Right under an open box it may be the agent list: never settled.
        let under_box = state(&boxed("⏺ Earlier.", &format!("{BYPASS}\n\n{menu}")));
        assert!(
            matches!(
                under_box,
                ActivityState::Unknown | ActivityState::BlockedOnPermission
            ),
            "{under_box:?}\n{menu}"
        );
    }
    // The marker in column 0, and no key hints.
    let flush = "Which colour?\n❯ ◯ Red\n  ◯ Blue\n";
    assert_eq!(question(flush).as_deref(), Some("Which colour?"));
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

/// BUILT, from memory of Claude Code's error messages; no document or capture
/// was read for them.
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

/// BUILT, from the limit rows in `trusty-architect/tests/parity_window5.rs`.
#[test]
fn usage_limit_without_a_menu_is_errored() {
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
}

/// An error or limit message with an open menu waits for a person.
///
/// BUILT, from memory of Claude Code's limit options.
#[test]
fn an_error_with_an_open_menu_is_blocked() {
    for notice in [
        "❯ go\n  ⎿  You've hit your limit · resets 2pm",
        "⏺ API Error: Request timed out.",
    ] {
        let menu = format!(
            "{notice}\n{RULE}\n What do you want to do?\n\n ❯ 1. Stop and wait for limit to \
             reset\n   2. Upgrade your plan\n\n Enter to confirm · Esc to cancel\n"
        );
        assert_eq!(question(&menu).as_deref(), Some("What do you want to do?"));
    }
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

/// BUILT, from memory of Claude Code's start and `/clear` screens.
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

/// Without key hints, a row directly under the options is output. A footer
/// stands apart from them.
#[test]
fn output_directly_under_quoted_options_is_not_a_footer() {
    let quoted = format!("{RULE}\n Go on?\n ❯ 1. Yes\n   2. No\n  Listening on 3\n");
    assert_eq!(state(&quoted), ActivityState::Unknown);
}

/// Output after a quoted dialog, with no input box and no `$` or `%` prompt.
#[test]
fn a_quoted_dialog_with_output_after_it_is_not_blocked() {
    for dialog in [PERMISSION, CHOICE] {
        for after in [
            "Listening on port 3000",
            "  Listening on port 3000",
            "4. fourth line of a list",
            "➜  repo git:(main) ✗",
            &format!("{RULE}\n  Showing detailed transcript · ctrl+o to toggle"),
        ] {
            let screen = format!("user@host dir % cat dialog.txt; npm start\n{dialog}{after}\n");
            assert_eq!(state(&screen), ActivityState::Unknown, "{after}");
        }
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
    let dialog = " Allow the tool?\n\n   [ Allow ]   [ Deny ]\n";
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

/// Markup or an arrow between two rules is not a `tcode` box, with or without
/// an old box above it. Neither is a quoted `tcode` box with output under it.
#[test]
fn a_row_with_an_angle_bracket_is_not_a_tcode_box() {
    let quoted = format!("{RULE}\ntcode> \n{RULE}\nstatus\nmore output\n");
    for row in ["<html>", "foo->bar", "list>", "tcode>x"] {
        let screen = format!("{RULE}\n{row}\n{RULE}\n");
        assert_eq!(state(&screen), ActivityState::Unknown, "{row}");
        let under_box = boxed("⏺ Earlier.", BYPASS) + &screen;
        assert_eq!(state(&under_box), ActivityState::Unknown, "{row}");
    }
    assert_eq!(state(&quoted), ActivityState::Unknown);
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

/// `text` cut into rows of `width` characters, as a narrow pane shows it.
fn wrapped(text: &str, width: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let rows = chars.chunks(width);
    rows.map(|r| format!(" {}\n", r.iter().collect::<String>()))
        .collect()
}

/// A token over two or more rows never reaches the question, at any width: no
/// six characters of it in a row.
#[test]
fn a_wrapped_token_is_never_in_the_question() {
    let body = "abcdefghijklmnopqrstuvwxyz0123456789";
    let github = format!("{}{body}", "ghp_");
    let aws = format!("{}{}", "AKIA", "ABCDEFGHIJKLMNOP");
    for token in [github.as_str(), aws.as_str()] {
        for width in 6..80 {
            let ask = wrapped(&format!("Push with {token} now?"), width);
            let menu = format!("{RULE}\n{ask}\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n");
            let block = format!("⏺{ask} ❯ 1. Yes\n   2. No\n\n Esc to cancel\n");
            let yes_no = wrapped(&format!("Use {token} for the push? [Y/n]"), width);
            for screen in [menu, block, yes_no] {
                let text = classify_screen(&screen).and_then(|v| v.question);
                let text = text.unwrap_or_default();
                let leaks = |part: &[u8]| text.contains(std::str::from_utf8(part).unwrap());
                let leaked = token.as_bytes().windows(6).any(leaks);
                assert!(!leaked, "width {width}: {text}\n{screen}");
            }
        }
    }
}

/// The token's first half is off the top of the capture.
#[test]
fn the_rest_of_a_token_at_the_top_row_is_not_in_the_question() {
    let menu = " stuvwxyz0123456789 now?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n";
    assert_eq!(question(menu), None);
    assert_eq!(question("vwxyz0123456789 for the push? [Y/n]"), None);
}

/// A question that wraps between words keeps its text.
#[test]
fn a_wrapped_question_without_a_token_is_kept() {
    let screen = format!(
        "{RULE}\n Do you want to make this edit\n to notes.md?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n"
    );
    assert_eq!(
        question(&screen).as_deref(),
        Some("Do you want to make this edit to notes.md?")
    );
}
