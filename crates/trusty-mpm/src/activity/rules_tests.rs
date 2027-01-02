//! One test per screen state, and the quoted-text cases (#14600, A2/A3).
//!
//! Each screen names its source. `REAL` screens are captures with names, paths
//! and conversation text replaced and the layout kept. `BUILT` screens are
//! made by hand from a layout described elsewhere, for layouts and states that
//! no capture shows.
//! Test: this file IS the test module.

use unicode_width::UnicodeWidthStr;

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

/// A built change of a screen.
trait Edit {
    /// `replace` that fails when `from` is not there. Without that, a test reads
    /// the unchanged screen and nobody sees it.
    fn edit(&self, from: &str, to: &str) -> String;
}

impl Edit for str {
    #[track_caller]
    fn edit(&self, from: &str, to: &str) -> String {
        assert!(self.contains(from), "{from:?} is not in:\n{self}");
        self.replace(from, to)
    }
}

/// REAL: the capture `tests/fixtures/session_screens/<name>.txt`.
///
/// Limits: Claude Code 2.1.358 and `tcode` 0.8.5, without hooks, status line,
/// plugins and MCP servers, so a live screen can look different.
macro_rules! real {
    ($name:literal) => {
        include_str!(concat!(
            "../../tests/fixtures/session_screens/",
            $name,
            ".txt"
        ))
    };
}

/// BUILT: `tests/fixtures/built_screens/<name>.txt`, screens with invented text.
/// Their layout is that of real screens that the rules missed on 2026-12-29.
macro_rules! built {
    ($name:literal) => {
        include_str!(concat!(
            "../../tests/fixtures/built_screens/",
            $name,
            ".txt"
        ))
    };
}

/// REAL: `tests/fixtures/fleet_screens/<name>.txt`, the pane text of a
/// `capture-pane` of a live fleet session, quoted in a transcript (#14600, A2).
///
/// Limits: the quote is trimmed: blank rows were removed and the capture starts
/// part way down the pane. Names, paths, accounts, message text and dates are
/// replaced; the session name keeps its length, so the rules keep their width.
macro_rules! fleet {
    ($name:literal) => {
        include_str!(concat!(
            "../../tests/fixtures/fleet_screens/",
            $name,
            ".txt"
        ))
    };
}

/// REAL: a Bash permission dialog.
const PERMISSION: &str = real!("permission-1");

/// REAL: a question with one choice.
const CHOICE: &str = real!("question-single-1");

/// BUILT, from the question box in `trusty-architect/tests/classify_ported.rs`:
/// an older layout, with a rule between the options.
const OLDER_CHOICE: &str = "⏺ I need a decision.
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
    assert_eq!(
        question(real!("permission-2")).as_deref(),
        Some("Do you want to create haiku.txt?")
    );
    // Narrow: the second and the third option wrap.
    assert_eq!(
        question(real!("permission-3")).as_deref(),
        Some("Do you want to proceed?")
    );
    // The marker may stand on a later option.
    let moved = PERMISSION
        .edit(" ❯ 1. Yes", "   1. Yes")
        .edit("   4. No", " ❯ 4. No");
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
    let asked = "Which fruit should we buy first?";
    for screen in [CHOICE, real!("question-single-2")] {
        assert_eq!(question(screen).as_deref(), Some(asked));
    }
    assert_eq!(question(OLDER_CHOICE).as_deref(), Some("Keep the cache?"));
}

/// Tick boxes, the cursor on a ticked and on an open one, and a narrow pane
/// where the question wraps behind a border.
#[test]
fn multi_select_question_is_blocked_with_its_question() {
    let snacks = "Which snacks should we pack?";
    let tools = "Which garden tools should we clean before the spring planting day?";
    for (screen, asked) in [
        (real!("question-multi-1"), snacks),
        (real!("question-multi-2"), snacks),
        (real!("question-multi-3"), tools),
    ] {
        assert_eq!(question(screen).as_deref(), Some(asked));
    }
}

/// The cursor on the `Submit` row, wide and narrow. No option has the marker
/// there, and the key hints differ from those of the option rows. #14600
#[test]
fn a_multi_select_with_the_cursor_on_submit_is_blocked() {
    let snacks = "Which snacks should we pack?";
    let tools = "Which garden tools should we clean before the spring planting day?";
    for (screen, asked) in [
        (real!("question-multi-4"), snacks),
        (real!("question-multi-5"), tools),
    ] {
        assert_eq!(question(screen).as_deref(), Some(asked));
        // BUILT: the key hints of the option rows.
        let toggle = screen.edit("enter to confirm", "space to toggle");
        assert_eq!(question(&toggle).as_deref(), Some(asked));
        // BUILT: output under the key hints, so the dialog is not open.
        let over = format!("{}\nuser@host dir %\n", screen.trim_end());
        assert_eq!(state(&over), ActivityState::Unknown);
    }
    // BUILT: the word alone proves nothing without the key hints of a dialog.
    let alone = format!("{RULE}\n Snacks\n\n  ❯    Submit\n");
    assert_eq!(state(&alone), ActivityState::Unknown);
    let dialog = format!("{alone}\n  esc to cancel\n");
    assert_eq!(question(&dialog).as_deref(), Some("Snacks"));
}

/// The cursor on the first and on the last option, and a narrow pane.
#[test]
fn plan_approval_is_blocked_with_its_question() {
    for screen in [real!("plan-1"), real!("plan-2"), real!("plan-3")] {
        assert_eq!(
            question(screen).as_deref(),
            Some("Would you like to proceed?")
        );
    }
}

/// Two options without numbers, wide and narrow.
#[test]
fn folder_trust_dialog_is_blocked_with_its_question() {
    for screen in [real!("yesno-1"), real!("yesno-3")] {
        assert_eq!(question(screen).as_deref(), Some("Trust this folder?"));
    }
}

/// An old input box higher in the capture does not hide a dialog under it.
#[test]
fn a_dialog_under_an_old_input_box_is_blocked() {
    let screen = boxed("⏺ Earlier.", BYPASS) + PERMISSION;
    assert!(question(&screen).is_some());
}

/// BUILT, next to the real `plan-*` screens: the option texts are in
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

/// Every dialog that Claude Code draws in the place of the input box: a long
/// permission dialog that a named rule closes, the same with its top off the
/// screen, a notice with choices, a list with tabs, a list with a preview, a
/// list with one row marked, and a slider without a marker. #14600
#[test]
fn a_dialog_is_known_by_its_frame() {
    // The rule that starts this one is off the top of the capture.
    let cut = built!("permission-long-cut");
    assert_eq!(state(cut), ActivityState::BlockedOnPermission);
    for screen in [
        built!("permission-long"),
        built!("notice-dialog"),
        built!("list-dialog"),
        built!("preview-dialog"),
        built!("rewind-dialog"),
        built!("slider-dialog"),
        built!("list-to-view"),
        built!("no-esc-dialog"),
        built!("no-hints-dialog"),
        built!("question-in-preview"),
    ] {
        assert_eq!(
            state(screen),
            ActivityState::BlockedOnPermission,
            "{screen}"
        );
        // A running turn, an old box and an old dialog above change nothing.
        let old = boxed("⏺ Hi.\n\n✻ Doing… (28s)", BYPASS) + PERMISSION;
        let after = format!("{old}\n⏺ Hi.\n\n✻ Doing… (28s)\n\n{screen}");
        assert_eq!(state(&after), ActivityState::BlockedOnPermission, "{after}");
    }
}

/// The stored text names what is asked, and never a row of the list.
#[test]
fn the_question_of_a_dialog_is_its_question_or_its_title() {
    for (screen, asked) in [
        (built!("permission-long"), "Do you want to proceed?"),
        (built!("permission-long-cut"), "Do you want to proceed?"),
        (built!("question-at-divider"), "Do you want to proceed?"),
        (
            built!("notice-dialog"),
            "This garden is looked after by another person",
        ),
        (
            built!("list-dialog"),
            "Permissions Recently blocked Allow Ask Deny Workspace",
        ),
        (
            built!("preview-dialog"),
            "Theme Choose the text style that looks best with your terminal",
        ),
        (built!("rewind-dialog"), "Rewind"),
        (built!("slider-dialog"), "Effort"),
        // A `?` in what the dialog shows is not its question.
        (built!("list-to-view"), "Background work"),
        (built!("question-in-preview"), "Pick a note"),
        (built!("viewer"), "Status Config Usage"),
    ] {
        assert_eq!(question(screen).as_deref(), Some(asked), "{screen}");
    }
}

/// The same dialogs quoted: in a reply, in the output of a tool, and in a shell
/// after the program has ended.
#[test]
fn a_quoted_dialog_is_not_blocked() {
    for dialog in [
        built!("permission-long-cut"),
        built!("notice-dialog"),
        built!("list-dialog"),
        built!("slider-dialog"),
        built!("list-to-view"),
        built!("no-esc-dialog"),
        built!("no-hints-dialog"),
        built!("viewer"),
    ] {
        let indent = |by: &str| dialog.replace('\n', &format!("\n{by}"));
        let reply = boxed(&format!("⏺ The pane showed:\n\n  {}", indent("  ")), BYPASS);
        assert_eq!(state(&reply), ActivityState::Done, "{reply}");
        let output = format!("⏺ Bash(cat pane.txt)\n  ⎿  {}", indent("     "));
        assert_eq!(state(&boxed(&output, BYPASS)), ActivityState::Done);
        let running = boxed(&format!("{output}\n\n✻ Doing… (28s)"), BYPASS);
        assert_eq!(state(&running), ActivityState::Working, "{running}");
        // Without the box, as while a screen is drawn.
        assert_eq!(state(&output), ActivityState::Unknown, "{output}");
        for after in ["\nuser@host garden % \n", "  ok\n", "\n  ok\n"] {
            let shell = format!("{dialog}{after}");
            assert_eq!(state(&shell), ActivityState::Unknown, "{shell}");
        }
    }
}

/// By the definitions, a view that only `esc` closes is blocked when it takes the
/// place of the input box. Every sign that this is not certain gives `Unknown`:
/// a pager, a diff, an ended program, a rule that is not Claude Code's, no title,
/// a running turn, or an input box right above.
#[test]
fn a_view_in_the_place_of_the_input_box_is_blocked() {
    let view = built!("viewer");
    assert_eq!(state(view), ActivityState::BlockedOnPermission);
    let from_rule = &view[view.find('─').expect("the rule")..];
    let diff: String = view.lines().map(|r| format!("+{r}\n")).collect();
    let context: String = view.lines().map(|r| format!(" {r}\n")).collect();
    for screen in [
        format!("{view}(END)\n"),
        format!("{view}:\n"),
        diff,
        context,
        format!("{view}\nResume this session with:\nclaude --resume garden\nuser@host % \n"),
        format!("Some output\n{from_rule}"),
        view.edit("Folder ", &format!("Folder {}", "wide ".repeat(12))),
        format!("{RULE}\n  esc to close\n"),
        view.edit("esc to close", "enter to send · esc to interrupt"),
        boxed("⏺ Hi.", BYPASS) + "\n" + from_rule,
    ] {
        assert_eq!(state(&screen), ActivityState::Unknown, "{screen}");
    }
}

/// With the input box still open, a view or a list to look at decides nothing.
/// A list that takes a choice still waits.
#[test]
fn a_view_beside_an_open_input_box_decides_nothing() {
    let done = "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM";
    let list = "  Work\n\n  ❯ water the beds\n    level of the tank\n\n";
    for hints in ["enter to view · esc to close", "esc to go back"] {
        let below = format!("{BYPASS}\n\n{list}  {hints}");
        assert_eq!(state(&boxed(done, &below)), ActivityState::Done, "{below}");
        assert_eq!(state(&boxed("", &below)), ActivityState::Idle, "{below}");
        let running = boxed("⏺ Hi.\n\n✻ Doing… (28s)", &below);
        assert_eq!(state(&running), ActivityState::Working, "{running}");
    }
    // With a rule of its own under the box, the box may be open or old.
    let ruled = boxed(done, BYPASS) + &format!("\n{RULE}\n{list}  enter to view · esc to close\n");
    assert_eq!(state(&ruled), ActivityState::Unknown);
}

/// A list or a slider beside an open input box that takes a choice, in any
/// words, never lets the rest of the screen decide.
#[test]
fn a_choice_beside_an_open_input_box_is_never_settled() {
    let list = "  Work\n\n  ❯ water the beds\n    level of the tank\n\n";
    let slider = "  Work\n\n  low ───▲─── high\n\n";
    for above in [
        "",
        "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM",
        "⏺ Hi.\n\n✻ Doing… (28s)",
    ] {
        for hints in [
            "enter to confirm · esc to close",
            "enter to apply · esc to close",
            "return to use it · esc to go back",
            "space to toggle · esc to close",
        ] {
            let screen = boxed(above, &format!("{BYPASS}\n\n{list}  {hints}"));
            assert_eq!(
                state(&screen),
                ActivityState::BlockedOnPermission,
                "{screen}"
            );
            let ruled = boxed(above, BYPASS) + &format!("\n{RULE}\n{list}  {hints}\n");
            assert_eq!(state(&ruled), ActivityState::BlockedOnPermission, "{ruled}");
            let arrows = format!("{BYPASS}\n\n{list}  ↓ to navigate · {hints}");
            assert_eq!(
                state(&boxed(above, &arrows)),
                ActivityState::Unknown,
                "{arrows}"
            );
            let slider = format!("{BYPASS}\n\n{slider}  {hints}");
            assert_eq!(
                state(&boxed(above, &slider)),
                ActivityState::Unknown,
                "{slider}"
            );
        }
    }
    // A hint of the input box itself.
    let footer = format!("{BYPASS}\n  enter to send");
    let working = boxed("⏺ Hi.\n\n✻ Doing… (28s)", &footer);
    assert_eq!(state(&working), ActivityState::Working);
}

/// REAL: the transcript view (`ctrl+o`) after an ended turn (1), and while a turn
/// runs (2, and 3 at 60 columns with its footer cut). The ended turn before the
/// running one is still on the screen.
#[test]
fn a_real_transcript_view_is_done_or_working() {
    let ended = real!("transcript-1");
    assert_eq!(state(ended), ActivityState::Done);
    assert_eq!(state(real!("transcript-2")), ActivityState::Working);
    assert_eq!(state(real!("transcript-3")), ActivityState::Working);
    // The start of the footer alone says that a turn runs.
    let runs = ended.edit("  Showing", "  working · Showing");
    let runs = runs.edit("          verbose", "verbose");
    assert_eq!(state(&runs), ActivityState::Working);
}

/// BUILT around the footer of `transcript-1`: the conversation decides, and the
/// view is never blocked. In a form that no capture shows it is not known.
#[test]
fn the_transcript_view_is_never_blocked() {
    let prompt = "❯ go\n\n⏺ Bash(ls)\n  ⎿  beds";
    let rule = "─".repeat(100);
    let footer = "  Showing detailed transcript · ctrl+o to toggle · ctrl+e to show all";
    for (end, want) in [
        ("✻ Doing… (28s)", ActivityState::Working),
        (
            "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM · 1 shell still running",
            ActivityState::Working,
        ),
        (
            "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM",
            ActivityState::Done,
        ),
        ("❯ go on\n  ⎿  Interrupted", ActivityState::Done),
        (
            "❯ go on\n\n∷ API Error: Connection refused",
            ActivityState::Errored,
        ),
        ("⏺ Hi.", ActivityState::Unknown),
        (
            "❯ /theme\n  ⎿  Theme picker dismissed",
            ActivityState::Unknown,
        ),
        ("❯ go on", ActivityState::Unknown),
        (
            "⏺ It asks:\n\n  ❯ 1. Yes\n    2. No",
            ActivityState::Unknown,
        ),
    ] {
        let above = format!("{prompt}\n\n{end}\n\n");
        assert_eq!(
            state(&format!("{above}{rule}\n{footer}\n\n")),
            want,
            "{end}"
        );
        let runs = format!("{above}{rule}\n  working · {}\n", footer.trim());
        assert_eq!(state(&runs), ActivityState::Working, "{end}");
        for unknown in [
            format!("{footer}\n"),
            format!("{rule}\n\n{footer}\n"),
            format!("{RULE}\n{footer}\n"),
            format!("{NAMED_RULE}\n{footer}\n"),
            format!("{rule}\n{footer}\n{rule}\n"),
            format!("{rule}\n{footer}\n  more\n"),
        ] {
            let screen = format!("{above}{unknown}");
            assert_eq!(state(&screen), ActivityState::Unknown, "{screen}");
        }
    }
    // The words in a reply over an open box, and in a shell.
    let words = "  Showing detailed transcript · ctrl+o to toggle";
    let reply = boxed(&format!("⏺ The footer says:\n\n{words}"), BYPASS);
    assert_eq!(state(&reply), ActivityState::Done);
    let shell = format!("⏺ Hi.\n\n✻ Cooked for 1s\n\n{RULE}\n{words}\nuser@host % \n");
    assert_eq!(state(&shell), ActivityState::Unknown);
}

/// The key hints of a dialog count in any wording; other text does not.
#[test]
fn key_hints_of_any_wording_are_read() {
    let ending = |hints: &str| state(&built!("viewer").edit("esc to close", hints));
    for hints in [
        "esc to skip this step for now",
        "←/esc to go back to the list",
        "press esc to leave it as it is",
        "ctrl+x x to close · esc to go back",
        "f/s to copy · escape to leave",
        "space to toggle",
        "esc then enter to open and answer",
    ] {
        assert_eq!(ending(hints), ActivityState::BlockedOnPermission, "{hints}");
    }
    for text in ["nothing to see here", "a word", "ctrl+o to toggle", "ok"] {
        assert_eq!(ending(text), ActivityState::Unknown, "{text}");
    }
}

// ── Working ──────────────────────────────────────────────────────────────────

/// BUILT. By the definitions, a hint on how to look at agents or tasks is no
/// running work; and a turn whose cancel was asked for runs while its timer does.
#[test]
fn a_hint_without_a_count_is_not_working_and_a_timer_is() {
    let done = "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM";
    for hint in [
        "← for agents",
        "↓ to manage",
        "/tasks to view agents",
        "← 9 agents",
    ] {
        let footer = format!("  ⏸ manual mode on · {hint}");
        assert_eq!(state(&boxed(done, &footer)), ActivityState::Done, "{hint}");
        assert_eq!(state(&boxed("", &footer)), ActivityState::Idle, "{hint}");
    }
    let cancel = "❯ go\n  ⎿  Interrupted\n\n✻ Interrupting… (12s)";
    assert_eq!(state(&boxed(cancel, BYPASS)), ActivityState::Working);
    let tcode = real!("tcode-3");
    let live = tcode
        .lines()
        .find(|r| r.starts_with("» "))
        .expect("live row");
    let cancel = tcode.edit(live, &format!("[tcode] cancelling…\n\n{live}"));
    assert_eq!(state(&cancel), ActivityState::Working);
}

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

/// A shell and a monitor that go on after the turn, wide and narrow; and the
/// first screen again after its shell has ended. Claude Code then takes the
/// count out of the finished row and out of the footer. #14600
#[test]
fn a_real_shell_or_monitor_is_working_until_it_has_ended() {
    for screen in [
        real!("background-shell-1"),
        real!("background-shell-2"),
        real!("monitor-1"),
        real!("monitor-2"),
    ] {
        assert_eq!(state(screen), ActivityState::Working, "{screen}");
    }
    assert_eq!(state(real!("background-shell-3")), ActivityState::Done);
}

/// BUILT: Claude Code also shows workflows, which run agents, in this row.
#[test]
fn waiting_for_background_workflows_is_working() {
    for what in ["1 background workflow", "2 background agents/workflows"] {
        let screen = boxed(&format!("⏺ x\n\n✻ Waiting for {what} to finish"), BYPASS);
        assert_eq!(state(&screen), ActivityState::Working, "{what}");
    }
}

/// BUILT: the footer count with the other kinds that Claude Code 2.1.358 names
/// beside shells and monitors, on a screen without a finished row.
#[test]
fn a_footer_count_of_mixed_kinds_is_working() {
    for running in [
        "1 shell, 1 monitor",
        "1 shell, 1 background agent",
        "2 shells, 1 MCP task, 3 monitors",
        "1 background dynamic workflow",
        "1 monitor, 2 cloud dynamic workflows",
        "1 shell, 1 Artifact comment monitor",
    ] {
        let footer = format!("  ⏸ manual mode on · {running} · ← 9 agents · ↓ to manage");
        let screen = boxed("⏺ started", &footer);
        assert_eq!(state(&screen), ActivityState::Working, "{running}");
    }
    for other in ["2 files", "1 shell, 2 files", "shell", "no shells"] {
        let screen = boxed("⏺ started", &format!("  ⏸ manual mode on · {other}"));
        assert_eq!(state(&screen), ActivityState::Done, "{other}");
    }
}

/// The order of the definitions: blocked, working, errored, done, idle. Each
/// screen shows its state and every later one.
#[test]
fn the_first_state_in_the_order_wins() {
    let ended = "❯ hello\n\n⏺ Hi.\n\n✻ Cooked for 1s · done 10:20 PM";
    let failed = format!("{ended}\n\n❯ go\n\n∷ API Error: Connection refused");
    let shell = "  ⏸ manual mode on · 1 shell · ← 9 agents";
    let working = boxed(&failed, shell);
    let blocked = format!("{working}\n{PERMISSION}");
    assert_eq!(state(&blocked), ActivityState::BlockedOnPermission);
    assert_eq!(state(&working), ActivityState::Working);
    let row = format!("{failed}\n\n✻ Cooked for 1s · done 10:24 PM · 1 shell still running");
    assert_eq!(state(&boxed(&row, BYPASS)), ActivityState::Working);
    assert_eq!(state(&boxed(&failed, BYPASS)), ActivityState::Errored);
    let finished = format!("{failed}\n\n✻ Cooked for 1s · done 10:24 PM");
    assert_eq!(state(&boxed(&finished, BYPASS)), ActivityState::Errored);
    assert_eq!(state(&boxed(ended, BYPASS)), ActivityState::Done);
}

/// The same order in `tcode`.
#[test]
fn the_first_state_in_the_order_wins_in_tcode() {
    let failed = "⏺ tcode · Hi.\n\n❯ go\n\n⏺ connection refused";
    let permission = real!("tcode-2");
    let prompt = "❯ add a greeting note";
    assert!(permission.contains(prompt));
    let blocked = permission.edit(prompt, &format!("{failed}\n\n{prompt}"));
    assert_eq!(state(&blocked), ActivityState::BlockedOnPermission);
    let working =
        tcode_at_rest(failed).edit("Ask anything, or /help for commands", "[thinking...]");
    assert_eq!(state(&working), ActivityState::Working);
    for chat in [failed.to_owned(), format!("{failed}\n\n[tcode] cancelled")] {
        assert_eq!(
            state(&tcode_at_rest(&chat)),
            ActivityState::Errored,
            "{chat}"
        );
    }
    let done = tcode_at_rest("⏺ tcode · Hi.");
    assert_eq!(state(&done), ActivityState::Done);
}

/// BUILT from the forms of the captures: a finished row that wraps, more than
/// one kind, and the footer in another mode.
#[test]
fn a_running_shell_or_monitor_is_working_after_a_finished_turn() {
    let done = "⏺ started\n\n✻ Cooked for 1s · done 10:24 PM";
    for running in [
        " · 1 monitor still running",
        " · 1 shell,\n  2 monitors still running",
        " · 1 shell, 2 monitors still\n  running",
    ] {
        let screen = boxed(&format!("{done}{running}"), BYPASS);
        assert_eq!(state(&screen), ActivityState::Working, "{running}");
    }
    for running in ["1 shell", "2 monitors", "1 shell, 2 monitors"] {
        let footer = format!("  ⏸ plan mode on (shift+tab to cycle) · {running} · ← 9 agents");
        let screen = boxed(done, &footer);
        assert_eq!(state(&screen), ActivityState::Working, "{running}");
    }
    // Words that are no display of the program: a reply, a tool's output, an
    // earlier turn, and a status line of the user.
    let earlier = "✻ Cooked for 1s · done 10:20 PM · 1 shell still running";
    for body in [
        format!("⏺ The monitor says 1 shell still running.\n\n  {earlier}\n\n{done}"),
        format!("⏺ Bash(cat log)\n  ⎿  {earlier}\n     ⏸ manual mode on · 1 shell\n\n{done}"),
        format!("⏺ Hi.\n\n{earlier}\n\n❯ go\n\n{done}"),
    ] {
        assert_eq!(state(&boxed(&body, BYPASS)), ActivityState::Done, "{body}");
    }
    let status_line = format!("  api · 1 shell · 2 monitors\n{BYPASS}");
    assert_eq!(state(&boxed(done, &status_line)), ActivityState::Done);
}

/// The capture, then BUILT from it: a retry without the `esc to interrupt` hint,
/// which a narrow pane can cut off. The turn still runs.
#[test]
fn an_automatic_retry_is_working() {
    assert_eq!(state(real!("error-4")), ActivityState::Working);
    for row in [
        "✻ Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED) · \
         retrying in 2s ·\n  attempt 4/10",
        "✻ Connection refused (ECONNREFUSED) ·\n  retrying in 2s · attempt 4/10",
        "✻ Waiting for API response · will retry in 5s",
    ] {
        let screen = boxed(&format!("❯ say ok\n\n{row}"), BYPASS);
        assert_eq!(state(&screen), ActivityState::Working, "{row}");
    }
}

/// The agent list as captured: wide and narrow, and with the cursor on the
/// first and on the second agent. The rest of the screen decides.
#[test]
fn a_real_agent_list_is_working_with_and_without_a_selected_row() {
    let selected = real!("agents-selected-1");
    for screen in [
        real!("agents-unselected-1"),
        real!("agents-unselected-2"),
        selected,
        real!("agents-selected-2"),
    ] {
        assert_eq!(state(screen), ActivityState::Working, "{screen}");
    }
    // BUILT from the captures: the cursor on the main row; and the turn over,
    // so that only the list shows the running agents.
    let on_main = selected.edit("❯ ◯", "  ◯").edit("  ⏺ main", "❯ ⏺ main");
    assert_eq!(state(&on_main), ActivityState::Working);
    let over = selected.edit("✻ Waiting for 2 background agents to finish", "");
    assert_eq!(state(&over), ActivityState::Working);
    // BUILT from two captures: a dialog above the list.
    for screen in [selected, on_main.as_str(), real!("agents-unselected-1")] {
        let marker = screen.find("⏺ main").expect("the list");
        let list = &screen[screen[..marker].rfind('\n').expect("a row above")..];
        for dialog in [
            PERMISSION,
            CHOICE,
            real!("question-multi-1"),
            real!("yesno-1"),
        ] {
            let both = format!("{}\n{list}", dialog.trim_end());
            assert!(question(&both).is_some(), "{both}");
        }
    }
}

/// BUILT, from memory of the agent list, with rows that no capture shows.
/// Someone who browses the list is not asked anything, so the rest of the
/// screen decides.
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

/// BUILT: no capture shows circles. The captured questions tick `[ ]` boxes
/// (`question-multi-*`), but another version may draw circles.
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
        wide.edit("❯ ◯", "❯ 1. ◯")
            .edit("  ◉", "  2. ◉")
            .edit("  ◯ F", "  3. ◯ F"),
        narrow.edit("❯ ◯", "❯ 1. ◯").edit("  ◯ L", "  2. ◯ L"),
        wide.edit("◯ U", "◯ 1. U")
            .edit("◉ L", "◉ 2. L")
            .edit("◯ F", "◯ 3. F"),
        narrow.edit("◯ U", "◯ 1. U").edit("◯ L", "◯ 2. L"),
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

/// A notice of Claude Code itself after the prompt: an expired login, a refused
/// connection, and an unknown model over four rows.
#[test]
fn a_real_error_notice_is_errored() {
    for screen in [real!("error-1"), real!("error-2"), real!("error-3")] {
        assert_eq!(state(screen), ActivityState::Errored, "{screen}");
    }
    // BUILT from `error-3`: a narrower pane needs more rows.
    let narrow =
        real!("error-3").edit(" the selected model\n  (", " the\n  selected\n  model\n  (");
    assert_eq!(state(&narrow), ActivityState::Errored);
    // BUILT: a notice with another text can be anything, unless the box offers
    // to try again.
    let other = real!("error-2").edit("API Error: Connection refused", "Something new");
    assert_eq!(state(&other), ActivityState::Errored);
    // The input row has a no-break space after the marker.
    let other = other.edit("❯\u{a0}Send a message to try again", "❯\u{a0}");
    assert_eq!(state(&other), ActivityState::Unknown);
}

/// BUILT, from memory of Claude Code's error messages, for layouts that no
/// capture shows.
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

/// BUILT, NOT REAL: no capture of a usage limit exists. From the limit rows in
/// `trusty-architect/tests/parity_window5.rs`.
#[test]
fn built_usage_limit_without_a_menu_is_errored() {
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

/// REAL: `usage-limit-2`, trimmed (blank rows removed). The limit row answers a
/// slash command after a finished turn; the footer counts nothing.
#[test]
fn real_usage_limit_under_a_slash_command_is_errored() {
    assert_eq!(state(fleet!("usage-limit-2")), ActivityState::Errored);
}

/// An error or limit message with an open menu waits for a person.
///
/// BUILT, NOT REAL, from memory of Claude Code's limit options.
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
/// after a finished turn, cut to its last rows; the box holds a suggestion. A
/// shell and two monitors still run, so the session works until they end.
#[test]
fn finished_turn_is_done_when_nothing_runs_in_the_background() {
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
    // Two displays of the shell and the monitors, and each is enough alone.
    assert_eq!(state(&screen), ActivityState::Working);
    let row = screen.edit(" · 1 shell, 2 monitors · ", " · ");
    let footer = screen.edit(" · 1 shell, 2 monitors still running", "");
    assert_eq!(state(&row), ActivityState::Working);
    assert_eq!(state(&footer), ActivityState::Working);
    let ended = row.edit(" · 1 shell, 2 monitors still running", "");
    assert_eq!(state(&ended), ActivityState::Done);
}

/// BUILT. A cancelled turn has ended. The row under the prompt or the stopped
/// command is as in the capture `question-multi-1`.
#[test]
fn a_cancelled_turn_is_done() {
    let row = "  ⎿  Interrupted · What should Claude do instead?";
    for head in ["❯ hello", "⏺ Bash(sleep 60)"] {
        let screen = boxed(&format!("{head}\n{row}"), BYPASS);
        assert_eq!(state(&screen), ActivityState::Done, "{head}");
    }
}

/// A finished turn that ends in a question in plain text. Nothing waits for a
/// choice: the box is open.
#[test]
fn a_question_in_plain_text_after_a_finished_turn_is_done() {
    assert_eq!(state(real!("yesno-2")), ActivityState::Done);
}

/// BUILT: a short turn shows no finished row, only the reply.
#[test]
fn reply_without_a_status_row_is_done() {
    assert_eq!(
        state(&boxed("❯ hello\n\n⏺ Hello. What next?", BYPASS)),
        ActivityState::Done
    );
}

/// A new session, wide, in plan mode, and narrow with a footer of two rows.
#[test]
fn a_new_session_is_idle() {
    for screen in [real!("idle-1"), real!("idle-2"), real!("idle-3")] {
        assert_eq!(state(screen), ActivityState::Idle, "{screen}");
    }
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

// ── Scrollback ───────────────────────────────────────────────────────────────

/// Every capture, with old screens above it.
///
/// Why: the supervisor captures with `capture-pane -p -S -60`: the visible pane
/// and up to 60 rows of scrollback. An old dialog or turn there must not change
/// what the screen below it says.
#[test]
fn old_screens_in_the_scrollback_change_no_verdict() {
    let old = [
        real!("permission-1"),
        real!("yesno-1"),
        real!("yesno-2"),
        real!("agents-selected-1"),
        real!("error-2"),
        real!("tcode-2"),
    ];
    for screen in [
        real!("agents-selected-1"),
        real!("agents-selected-2"),
        real!("agents-unselected-1"),
        real!("agents-unselected-2"),
        real!("background-shell-1"),
        real!("background-shell-2"),
        real!("background-shell-3"),
        real!("error-1"),
        real!("error-2"),
        real!("error-3"),
        real!("error-4"),
        real!("idle-1"),
        real!("idle-2"),
        real!("idle-3"),
        real!("monitor-1"),
        real!("monitor-2"),
        real!("permission-1"),
        real!("permission-2"),
        real!("permission-3"),
        real!("plan-1"),
        real!("plan-2"),
        real!("plan-3"),
        real!("question-multi-1"),
        real!("question-multi-2"),
        real!("question-multi-3"),
        real!("question-multi-4"),
        real!("question-multi-5"),
        real!("question-single-1"),
        real!("question-single-2"),
        real!("tcode-1"),
        real!("tcode-2"),
        real!("tcode-3"),
        real!("tcode-4"),
        real!("tcode-5"),
        real!("yesno-1"),
        real!("yesno-2"),
        real!("yesno-3"),
    ] {
        for above in old {
            assert_eq!(
                read(&format!("{above}{screen}")),
                read(screen),
                "{above}{screen}"
            );
        }
    }
}

/// These two captures hold 53 rows of a pane of 50, so three rows of
/// scrollback. The visible pane alone reads the same.
#[test]
fn the_visible_pane_alone_reads_the_same() {
    for screen in [real!("question-multi-1"), real!("question-multi-2")] {
        let rows: Vec<&str> = screen.lines().collect();
        let visible = rows[rows.len() - 50..].join("\n");
        assert_eq!(read(&visible), read(screen));
        assert_eq!(read(screen).state, ActivityState::BlockedOnPermission);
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

/// Each captured dialog, quoted under a block, above an open box, and with
/// output after it.
#[test]
fn a_real_dialog_that_is_quoted_is_not_blocked() {
    for dialog in [
        real!("permission-1"),
        real!("permission-2"),
        real!("permission-3"),
        real!("plan-1"),
        real!("plan-2"),
        real!("plan-3"),
        real!("question-single-1"),
        real!("question-single-2"),
        real!("question-multi-1"),
        real!("question-multi-2"),
        real!("question-multi-3"),
        real!("yesno-1"),
        real!("yesno-3"),
    ] {
        assert_eq!(
            state(&quoted("⏺ The dialog said:", dialog)),
            ActivityState::Done,
            "{dialog}"
        );
        assert_ne!(
            state(&boxed(dialog, BYPASS)),
            ActivityState::BlockedOnPermission,
            "{dialog}"
        );
        for after in ["Listening on port 3000", "\n  Listening on port 3000"] {
            let screen = format!("{}\n{after}\n", dialog.trim_end());
            assert_eq!(state(&screen), ActivityState::Unknown, "{screen}");
        }
    }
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
        "⏺ The pane showed:\n\n  ∷ API Error: Connection refused",
        "⏺ Login expired sessions are handled now.",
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
    // The captured dialogs write their key hints in small letters.
    let hinted = " Allow the tool\n\n   [ Allow ]   [ Deny ]\n\n tab to amend · esc to cancel\n";
    let under_box = boxed("⏺ Earlier.", BYPASS) + hinted;
    assert_eq!(state(&under_box), ActivityState::Unknown);
}

// ── tcode ────────────────────────────────────────────────────────────────────

/// The five `tcode` captures: a new session, an open permission panel, the
/// approved command at work, two finished turns, and a failed run. The screens
/// are real; the replies, tool calls and the error come from its mock client.
#[test]
fn tcode_screens_read_idle_blocked_working_done_and_errored() {
    assert_eq!(state(real!("tcode-1")), ActivityState::Idle);
    // The live turn row and the input box stay under the panel, and working
    // must not win there.
    assert_eq!(
        question(real!("tcode-2")).as_deref(),
        Some("pm wants to run bash")
    );
    assert_eq!(state(real!("tcode-3")), ActivityState::Working);
    assert_eq!(state(real!("tcode-4")), ActivityState::Done);
    assert_eq!(state(real!("tcode-5")), ActivityState::Errored);
}

/// BUILT, from the widgets in `trusty-code-tui` (`permission_prompt.rs`,
/// `turn_rows.rs`, `input_composer.rs`), for rows that no capture shows.
#[test]
fn built_tcode_rows_read_working_and_quoted() {
    let screen = |above: &str, input: &str| {
        format!("⏺ tcode · Here:\n{above}{RULE}\ntcode> {input}\n{RULE}\ncontext 6%\n")
    };
    for busy in ["draft text        [thinking...]", "        [cancelling...]"] {
        assert_eq!(state(&screen("", busy)), ActivityState::Working, "{busy}");
    }
    // The panel's rows with other text under them.
    let panel = "⏸ permission pm wants to run bash\n  sleep 15\n  matched rule: bash\n  \
                 [y] allow once   [a] allow for session   [n/Esc] deny\n";
    let quoted = format!("{panel}That was the panel.\n");
    let idle = "Ask anything, or /help for commands";
    assert_eq!(state(&screen(&quoted, idle)), ActivityState::Done);
}

/// A `tcode` screen where no turn runs. BUILT: `chat` holds rows as
/// `trusty-code-tui` draws them (`widgets/scrollback.rs`, `turn_rows.rs`).
fn tcode_at_rest(chat: &str) -> String {
    let hint = "Ask anything, or /help for commands";
    format!("❯ go\n\n{chat}\n\n{RULE}\ntcode> {hint}\n{RULE}\ncontext 6%\n")
}

/// BUILT. `tcode` writes its label before a reply and only `⏺ ` before the text
/// that ends a failed turn, whatever that text says: a lost connection
/// (`tui_client/session_events.rs`), or a reply with the error added to it
/// (`app/reduce.rs`). The error can stand above a later tool group.
#[test]
fn a_failed_tcode_turn_is_errored_whatever_its_text() {
    let lost = "[tcode] Connection lost: stream error: closed; reconnecting…\n\n\
                ⏺ connection lost: stream error after 5 reconnect attempts: closed; giving up";
    let added = "⏺ I will read the file.error: the run ended with status `failed`";
    let above_tools = format!("{added}\n\n⏺ Ran 1 command (1 failed)  (ctrl+o to expand)");
    let like_tools = "⏺ Ran 3 commands and then error: the run ended with status `failed`";
    let bare = "⏺\n   ⬡ code\n   let x = 1;";
    for chat in [lost, added, above_tools.as_str(), like_tools, bare] {
        assert_eq!(
            state(&tcode_at_rest(chat)),
            ActivityState::Errored,
            "{chat}"
        );
    }
}

/// BUILT. A `[tcode]` notice the rules do not know never reads done or idle,
/// after a reply, after a tool group or alone.
#[test]
fn an_unknown_tcode_notice_is_unknown() {
    for notice in [
        "[tcode] Connection lost: connection failed: refused; reconnecting…",
        "[tcode] error: run failed: no such model",
        "[tcode] cancel failed: refused. The turn is still assumed to be running",
        "[tcode] something new",
    ] {
        for before in ["", "⏺ tcode · Hi.\n\n", "⏺ Ran 1 command\n\n"] {
            // By the definitions, a notice that names no failure decides
            // nothing under a reply that has ended.
            if notice.ends_with("new") && before.contains("Hi.") {
                let chat = format!("{before}{notice}");
                assert_eq!(state(&tcode_at_rest(&chat)), ActivityState::Done);
                continue;
            }
            let chat = format!("{before}{notice}");
            assert_eq!(
                state(&tcode_at_rest(&chat)),
                ActivityState::Unknown,
                "{chat}"
            );
        }
        let tools_after = format!("{notice}\n\n⏺ Ran 1 command");
        assert_eq!(state(&tcode_at_rest(&tools_after)), ActivityState::Unknown);
    }
    // The top of a long reply or error is out of view.
    let cut = tcode_at_rest("   the rest of a text").edit("❯ go\n", "");
    assert_eq!(state(&cut), ActivityState::Unknown);
}

/// BUILT. The notices and the tool groups of a turn that went well.
#[test]
fn known_tcode_rows_after_a_turn_are_done() {
    let allowed = "[tcode] permission: pm — allow_once (by client)";
    let open = "⏺ Ran 2 commands  (ctrl+o to collapse)\n  ⎿  bash(ls) · ok\n  ⎿  bash(pwd) · ok";
    let with_notice = format!("⏺ Ran 1 command\n\n{allowed}");
    for chat in [
        "⏺ tcode · Hi.",
        "⏺ tcode · Hi.\n\n[tcode] cancelled",
        "[tcode] cancelled",
        "⏺ tcode ·\n   ⬡ code\n   let x = 1;",
        "⏺ Ran 12 commands (3 failed)  (ctrl+o to\nexpand)",
        open,
        with_notice.as_str(),
    ] {
        assert_eq!(state(&tcode_at_rest(chat)), ActivityState::Done, "{chat}");
    }
}

/// BUILT from the capture `tcode-3`. A long draft hides the busy label of the
/// input row (`input_composer.rs`); the live row above the box still shows the
/// running turn, also with messages in the queue.
#[test]
fn a_running_tcode_turn_with_a_long_draft_is_working() {
    let draft = format!("tcode> {}", "word ".repeat(30));
    let screen = real!("tcode-3").edit("tcode> Ctrl-C to cancel", &draft);
    assert_eq!(state(&screen), ActivityState::Working);
    let after = "queued lines are sent in order after this turn";
    let queued = screen.edit(after, &format!("{after}\n  1. next\n  … 2 more"));
    assert_eq!(state(&queued), ActivityState::Working);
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

/// BUILT. By the definitions, the output of a slash command is no turn: alone it
/// is idle, and else the turn above it decides.
#[test]
fn the_output_of_a_slash_command_is_no_turn() {
    let output = "❯ /model\n  ⎿  Kept model as Haiku 5.5\n\n❯ /theme\n  ⎿  Theme picker dismissed";
    assert_eq!(state(&boxed(output, BYPASS)), ActivityState::Idle);
    for (turn, want) in [
        (
            "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM",
            ActivityState::Done,
        ),
        ("∷ API Error: Connection refused", ActivityState::Errored),
        (
            "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM · 1 shell still running",
            ActivityState::Working,
        ),
    ] {
        let screen = boxed(&format!("❯ go\n\n{turn}\n\n{output}"), BYPASS);
        assert_eq!(state(&screen), want, "{screen}");
    }
    // A command that started a turn, and a prompt that starts with a path.
    let review = "❯ /review 7\n  ⎿  Interrupted · What should Claude do instead?";
    assert_eq!(state(&boxed(review, BYPASS)), ActivityState::Done);
    let path = "⏺ Hi.\n\n❯ /srv/garden/beds.txt is wrong\n  ⎿  read beds.txt";
    assert_eq!(state(&boxed(path, BYPASS)), ActivityState::Idle);
}

/// The same words in the conversation right above a dialog, or in what the dialog
/// shows, hide no prompt.
#[test]
fn the_words_of_the_transcript_view_hide_no_dialog() {
    let words = "  Showing detailed transcript · ctrl+o to toggle";
    for dialog in [
        PERMISSION,
        CHOICE,
        real!("permission-3"),
        real!("question-multi-4"),
        real!("plan-1"),
        real!("yesno-1"),
        built!("notice-dialog"),
        built!("list-dialog"),
        built!("slider-dialog"),
        built!("list-to-view"),
        built!("permission-long"),
    ] {
        let rows: Vec<&str> = dialog.lines().collect();
        let top = rows
            .iter()
            .rposition(|r| r.starts_with('─') && !r.contains("garden"));
        let top = top.expect("the rule that starts the dialog");
        let options = rows[top..]
            .iter()
            .position(|r| r.trim_start().starts_with('❯'));
        // Right above the rule, as the first row under it, and right above the
        // options.
        for (at, words) in [top, top + 1, top + options.unwrap_or(1)]
            .into_iter()
            .flat_map(|at| [(at, words), (at, "  working · Showing detailed transcript")])
        {
            let mut rows = rows.clone();
            rows.insert(at, words);
            let screen = rows.join("\n") + "\n";
            assert_eq!(
                state(&screen),
                ActivityState::BlockedOnPermission,
                "{screen}"
            );
        }
        // Above the blank row that parts the conversation from the dialog.
        let above = format!(
            "⏺ The footer says:\n\n{words}\n\n{}\n",
            rows[top..].join("\n")
        );
        assert_eq!(state(&above), ActivityState::BlockedOnPermission, "{above}");
    }
    // Above and inside the permission panel of `tcode`.
    let panel: Vec<&str> = real!("tcode-2").lines().collect();
    let header = panel.iter().position(|r| r.starts_with("⏸ permission "));
    let header = header.expect("the panel's first row");
    for at in header..header + 4 {
        let mut rows = panel.clone();
        rows.insert(at, words);
        let screen = rows.join("\n") + "\n";
        assert_eq!(question(&screen).as_deref(), Some("pm wants to run bash"));
    }
    // Inside a dialog whose rule is off the top of the capture.
    let cut = format!("{words}\n{}", built!("permission-long-cut"));
    assert_eq!(state(&cut), ActivityState::BlockedOnPermission);
}

/// REAL: a `!` command that runs after an ended turn (1), or with no ended turn
/// on the screen (3), and the first one after it ended and Claude Code took a
/// turn of its own (2). No capture shows a command that ends without such a turn.
#[test]
fn a_real_shell_command_is_working_until_it_has_ended() {
    for screen in [real!("bang-shell-1"), real!("bang-shell-3")] {
        assert_eq!(state(screen), ActivityState::Working, "{screen}");
        // BUILT: the rows under the command alone, without the footer's hint.
        let rows = screen.edit("esc to interrupt", "? for shortcuts");
        assert_eq!(state(&rows), ActivityState::Working, "{rows}");
    }
    assert_eq!(state(real!("bang-shell-2")), ActivityState::Done);
}

/// BUILT. By the definitions, the output of a `!` command is no turn: the turn
/// above it decides, and without one the screen is idle. A command that still
/// runs is work.
#[test]
fn the_output_of_a_shell_command_is_no_turn() {
    let output = "! ls beds\n  ⎿  bed-01.txt\n     bed-02.txt";
    let done = "❯ go\n\n⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM";
    let under = |turn: &str, shell: &str| state(&boxed(&format!("{turn}\n\n{shell}"), BYPASS));
    let error = "❯ go\n\n∷ API Error: Connection refused";
    let quoted = "! cat log\n  ⎿  API Error: 529 Overloaded";
    for (turn, shell, want) in [
        (done, output, ActivityState::Done),
        ("❯ go\n\n⏺ Hi.", output, ActivityState::Done),
        (error, output, ActivityState::Errored),
        ("", output, ActivityState::Idle),
        (done, quoted, ActivityState::Done),
        ("", quoted, ActivityState::Idle),
        (done, "! sleep 60\n  ⎿  Running…", ActivityState::Working),
        (
            error,
            "! make\n  ⎿  one\n     … +3 lines (5s)\n     (ctrl+b to run in background)",
            ActivityState::Working,
        ),
        // Neither output nor `Running…` yet.
        (done, "! sleep 60", ActivityState::Unknown),
        // Claude Code answers the output with a turn.
        (
            "",
            "! ls\n  ⎿  a\n\n⏺ One file.\n\n✻ Cooked for 1s · done 10:24 PM",
            ActivityState::Done,
        ),
        (
            done,
            "! ls\n  ⎿  a\n  ⎿  API Error: 529 Overloaded",
            ActivityState::Errored,
        ),
    ] {
        assert_eq!(under(turn, shell), want, "{turn}\n{shell}");
    }
}

/// BUILT. By the definitions, a notice with an unknown text, such as one of a
/// hook, decides nothing: the reply above it does. Without a visible end the
/// screen is unknown.
#[test]
fn an_unknown_notice_under_a_reply_decides_nothing() {
    let hook = "∷ Ran 4 stop hooks (ctrl+o to expand)\n  ⎿  Stop hook failed\n     \
                /bin/sh: helper: command not found";
    let finished = "✻ Cooked for 1s · done 10:24 PM";
    for (above, want) in [
        ("⏺ Hi.", ActivityState::Done),
        (
            "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM",
            ActivityState::Done,
        ),
        (
            "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM · 1 shell still running",
            ActivityState::Working,
        ),
        ("⏺ API Error: Request timed out.", ActivityState::Errored),
        ("∷ API Error: Connection refused", ActivityState::Errored),
        ("  ⎿  Interrupted", ActivityState::Done),
        ("⏺ Bash(ls)\n  ⎿  beds", ActivityState::Unknown),
        ("⏺ Read 2 files (ctrl+o to expand)", ActivityState::Unknown),
        ("", ActivityState::Unknown),
    ] {
        let screen = boxed(&format!("❯ go\n\n{above}\n\n{hook}"), BYPASS);
        assert_eq!(state(&screen), want, "{screen}");
    }
    let screen = |footer: &str| state(&boxed(&format!("⏺ Hi.\n\n{hook}"), footer));
    let counted = "  ⏸ manual mode on · 1 shell · ? for shortcuts";
    assert_eq!(screen(counted), ActivityState::Working);
    let done = format!("⏺ Hi.\n\n{hook}\n\n{finished}");
    assert_eq!(state(&boxed(&done, BYPASS)), ActivityState::Done);
}

/// BUILT. An error notice with an unknown text: the empty box offers to try
/// again. The same words in a draft after a reply are no error.
#[test]
fn a_notice_with_an_offer_to_try_again_is_errored() {
    let offer = |body: &str| boxed(body, BYPASS).edit("❯ \n", "❯ Send a message to try again\n");
    let notice = "❯ go\n\n∷ Request timed out. A proxy may hold responses.";
    assert_eq!(state(&offer(notice)), ActivityState::Errored);
    assert_eq!(state(&boxed(notice, BYPASS)), ActivityState::Unknown);
    assert_eq!(state(&offer("⏺ Hi.")), ActivityState::Done);
}

/// BUILT. `/help` of `tcode` prints a list and starts no turn.
#[test]
fn tcode_help_is_no_turn() {
    let help = "❯ /help\n\n[tcode] Available commands:  /help — Show available commands\n\
                Expand or collapse the newest tool-call card";
    let done = tcode_at_rest(&format!("⏺ tcode · Hi.\n\n{help}"));
    assert_eq!(state(&done), ActivityState::Done);
    let failed = tcode_at_rest(&format!("⏺ connection refused\n\n{help}"));
    assert_eq!(state(&failed), ActivityState::Errored);
    let alone = tcode_at_rest(help).edit("❯ go\n", "");
    assert_eq!(state(&alone), ActivityState::Idle);
    // A cancel that was asked for, with and without its end.
    let cancelled = tcode_at_rest("[tcode] cancelling…\n\n[tcode] cancelled");
    assert_eq!(state(&cancelled), ActivityState::Done);
    let open = tcode_at_rest("[tcode] cancelling…");
    assert_eq!(state(&open), ActivityState::Unknown);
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

// ── Rules that a long session name fills ─────────────────────────────────────

/// BUILT. The rule of a pane `width` columns wide with `name` in it.
fn name_row(name: &str, width: usize) -> String {
    let dashes = "─".repeat(width - 3 - name.width());
    format!("{dashes} {name} ─")
}

/// BUILT. Rules with names of many lengths: 0 to 9 dashes left, cut off, with a
/// dash at the end, with blanks, and with double-width signs, filled, cut and
/// short. All names are invented.
fn name_rows(width: usize) -> Vec<String> {
    let room = width - 3;
    let text = |n: usize| "garden-".chars().cycle().take(n).collect::<String>();
    let mut names: Vec<String> = (0..=9).map(|dashes| text(room - dashes)).collect();
    names.extend([
        format!("{}…", text(room - 1)),
        format!("{}-", text(room - 1)),
        format!("[Rosa] water: {}…", text(room - 15)),
        "庭".repeat(room / 2),
        format!("{}…", "庭".repeat((room - 1) / 2)),
        format!("🌱 {}", text(room - 3)),
        "庭の水やり".to_owned(),
    ]);
    names.iter().map(|name| name_row(name, width)).collect()
}

/// `body` above an open input box that holds `input`, under the rule `row`.
fn boxed_under(row: &str, body: &str, input: &str) -> String {
    let rule = "─".repeat(row.width());
    format!("{body}\n\n{row}\n❯ {input}\n{rule}\n  TM 2.0.2 ● | example/project\n{BYPASS}\n")
}

/// `dialog` without the rule that closes it.
fn unclosed(dialog: &str) -> &str {
    let dialog = dialog.trim_end();
    match dialog.rsplit_once('\n') {
        Some((above, last)) if last.starts_with('─') => above.trim_end(),
        _ => dialog,
    }
}

/// Dialogs of every kind, and the width of their pane.
fn dialogs() -> Vec<(&'static str, usize)> {
    [
        PERMISSION,
        CHOICE,
        real!("permission-3"),
        real!("question-multi-1"),
        real!("question-multi-4"),
        real!("plan-1"),
        real!("yesno-1"),
        built!("permission-long"),
        built!("permission-long-cut"),
        built!("notice-dialog"),
        built!("list-dialog"),
        built!("preview-dialog"),
        built!("rewind-dialog"),
        built!("slider-dialog"),
        built!("no-esc-dialog"),
        built!("no-hints-dialog"),
        built!("viewer"),
    ]
    .into_iter()
    .map(|dialog| {
        let edge = dialog.lines().find(|r| r.starts_with(['─', '╌']));
        (dialog, edge.expect("a rule or a dashed row").width())
    })
    .collect()
}

/// #14600: with a long name the row above the box has few dashes or none. Every
/// state reads as with a short name, in panes of several widths.
#[test]
fn a_name_that_fills_the_rule_of_the_box_changes_no_state() {
    for row in [40, 80, 133].into_iter().flat_map(name_rows) {
        for (body, want) in [
            (
                " ▐▛███▜▌   Claude Code v2.0.0\n▝▜█████▛▘  Opus · Claude Max",
                ActivityState::Idle,
            ),
            ("⏺ Hi.\n\n✻ Doing… (28s)", ActivityState::Working),
            (
                "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM",
                ActivityState::Done,
            ),
            (
                "❯ go\n\n∷ API Error: Connection refused",
                ActivityState::Errored,
            ),
        ] {
            for input in ["", "water the beds\n  and the herbs"] {
                let screen = boxed_under(&row, body, input);
                assert_eq!(state(&screen), want, "{screen}");
            }
        }
        // A dialog under an old box with such a rule.
        let under = boxed_under(&row, "⏺ Earlier.", "") + PERMISSION;
        assert!(question(&under).is_some(), "{under}");
    }
}

/// #14600: the name fills the rule under a dialog. The dialog reads as with a
/// short name there, also when blank rows or the agent list stand around the
/// rule, and when the top of the dialog is off the screen.
#[test]
fn a_name_that_fills_the_rule_under_a_dialog_hides_no_dialog() {
    let agents = "\n  ⏺ main\n  ◯ engineer  Reading…  2m 47s · ↓ 2k tokens\n";
    for (dialog, width) in dialogs() {
        let dialog = unclosed(dialog);
        let short = format!("{dialog}\n{}\n", name_row("garden-02", width));
        let want = read(&short);
        assert_eq!(want.state, ActivityState::BlockedOnPermission, "{short}");
        for row in name_rows(width) {
            for screen in [
                format!("{dialog}\n{row}\n\n"),
                format!("{dialog}\n\n\n\n{row}\n"),
                format!("{dialog}\n{row}\n{agents}"),
            ] {
                assert_eq!(read(&screen), want, "{screen}");
            }
        }
    }
    // No rule and no dashed row in view, and no row is wider than the name row.
    let cut = " Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n esc to cancel";
    for row in name_rows(60) {
        assert!(question(&format!("{cut}\n{row}\n")).is_some(), "{row}");
    }
}

/// #14600: the name fills the rule on top of a dialog, alone or with the one
/// under it, or the rule of the old box right above the dialog.
#[test]
fn a_name_that_fills_the_rule_on_top_of_a_dialog_hides_no_dialog() {
    for (dialog, width) in dialogs() {
        let dialog = unclosed(dialog);
        let rule = "─".repeat(width);
        // `permission-long-cut` shows no such rule.
        let Some((above, inside)) = dialog.split_once(&format!("{rule}\n")) else {
            continue;
        };
        let open = read(dialog);
        let closed = read(&format!("{dialog}\n{}\n", name_row("garden-02", width)));
        for verdict in [&open, &closed] {
            assert_eq!(verdict.state, ActivityState::BlockedOnPermission);
        }
        for row in name_rows(width) {
            for (screen, want) in [
                (format!("{above}{row}\n{inside}\n"), &open),
                (format!("{above}{row}\n{inside}\n{row}\n"), &closed),
                (format!("❯ /usage\n{row}\n\n{rule}\n{inside}\n"), &open),
            ] {
                assert_eq!(&read(&screen), want, "{screen}");
            }
        }
    }
}

/// #14600: a text row that is by chance as wide as the pane, or a quoted name
/// row, is no rule: it opens and closes no box and no dialog.
#[test]
fn a_text_row_as_wide_as_the_pane_is_no_rule() {
    let done = "⏺ Hi.\n\n✻ Cooked for 1s · done 10:24 PM";
    let text = format!("  {} ─", "beds ".repeat(12)[..56].replace("s b", "s-b"));
    assert_eq!(text.width(), RULE.width());
    // A row with 10 dashes or more is a rule wherever it stands.
    let filled = name_rows(RULE.width()).into_iter().filter(|r| !is_rule(r));
    for row in filled {
        // Above an old prompt: no box, also with a rule of another width, or
        // with a reply before the next rule.
        for screen in [
            format!("{row}\n❯ go on\n\n⏺ Hi.\n"),
            format!("{row}\n❯ go on\n\n⏺ Hi.\n{RULE}\n  Some text.\n"),
            format!("{row}\n❯ go on\n{}\n  Some text.\n", "─".repeat(50)),
            format!("⏺ Look:\n\n{text}\n❯ go on\n{RULE}\n  Some text.\n"),
            format!("⏺ Look:\n\n{text}\n"),
        ] {
            assert_eq!(state(&screen), ActivityState::Unknown, "{screen}");
        }
        let above = format!("⏺ Look:\n\n{text}\n\n❯ go on\n\n{done}");
        let screen = boxed_under(&row, &above, "");
        assert_eq!(state(&screen), ActivityState::Done, "{screen}");
        for dialog in [
            built!("notice-dialog"),
            built!("no-esc-dialog"),
            built!("no-hints-dialog"),
            built!("slider-dialog"),
            built!("viewer"),
        ] {
            let dialog = unclosed(dialog);
            // An old dialog with other output under it.
            let wide = name_rows(RULE.width() + 1).remove(0);
            for under in [
                format!("\n{text}\n"),
                format!("{wide}\n"),
                format!("{row}\n\n  ok\n"),
                format!("{row}\nuser@host garden % \n"),
                format!("{}\n{row}\n", "beds".repeat(15)),
            ] {
                let screen = format!("{dialog}\n{under}");
                assert_eq!(state(&screen), ActivityState::Unknown, "{screen}");
            }
            // An old dialog, and a quoted one, above an open box.
            let old = format!("{dialog}\n{row}\n");
            let quote = format!("⏺ The pane showed:\n\n  {}", old.replace('\n', "\n  "));
            for above in [format!("{old}\n{done}"), format!("{quote}\n\n{done}")] {
                let screen = boxed_under(&row, &above, "");
                assert_eq!(state(&screen), ActivityState::Done, "{screen}");
            }
            // The quoted one at the end of a screen without a box.
            assert_eq!(state(&quote), ActivityState::Unknown, "{quote}");
        }
    }
}

// ── Notices of a new session, and more error texts ───────────────────────────

/// BUILT. A mistyped command starts nothing, so a new session stays idle. Any
/// other notice there, and any sign of a turn, does not. #14600
#[test]
fn a_mistyped_command_in_a_new_session_is_idle() {
    let banner = " ▐▛███▜▌   Claude Code v2.0.0\n▝▜█████▛▘  Opus · Claude Max\n\n  A tip.";
    let typo = "∷ Unknown command: /waterr. Did you mean /water?";
    let other = "∷ Something new about /water";
    let output = "❯ /plan\n  ⎿  Turned on plan mode";
    for (above, want) in [
        (typo.to_owned(), ActivityState::Idle),
        (format!("{output}\n\n{typo}"), ActivityState::Idle),
        (format!("{typo}\n\n{typo}"), ActivityState::Idle),
        (other.to_owned(), ActivityState::Unknown),
        (format!("{other}\n\n{typo}"), ActivityState::Unknown),
        (format!("{typo}\n\n{other}"), ActivityState::Unknown),
        (format!("❯ go\n\n{typo}"), ActivityState::Unknown),
        (
            format!("⏺ Bash(ls)\n  ⎿  beds\n\n{typo}"),
            ActivityState::Unknown,
        ),
        (format!("⏺ Hi.\n\n{typo}"), ActivityState::Done),
        (
            format!("❯ go\n\n∷ API Error: Connection refused\n\n{typo}"),
            ActivityState::Errored,
        ),
    ] {
        let screen = boxed(&format!("{banner}\n\n{above}"), BYPASS);
        assert_eq!(state(&screen), want, "{screen}");
    }
    // The end of a reply that starts off the screen.
    let cut = boxed(&format!("  and the last bed.\n\n{typo}"), BYPASS);
    assert_eq!(state(&cut), ActivityState::Unknown);
}

/// BUILT. The notice of a request that is too large, and what the empty box
/// offers after it: each is enough alone. The same words in a reply or in a
/// draft are no error. #14600
#[test]
fn a_request_that_is_too_large_is_errored() {
    let notice = "❯ go\n\n∷ Request too large (max 8MB). Too many pictures.\n  Run /compact";
    assert_eq!(state(&boxed(notice, BYPASS)), ActivityState::Errored);
    let offer = |body: &str| boxed(body, BYPASS).edit("❯ \n", "❯\u{a0}Run /rewind to go back\n");
    assert_eq!(
        state(&offer("❯ go\n\n∷ Something new.")),
        ActivityState::Errored
    );
    assert_eq!(state(&offer("⏺ Hi.")), ActivityState::Done);
    let reply = "❯ go\n\n⏺ Request too large is the text that you will see.";
    assert_eq!(state(&boxed(reply, BYPASS)), ActivityState::Done);
}

/// BUILT. Log rows written over the input box of `tcode` leave no box to read.
/// #14600
#[test]
fn a_tcode_box_with_log_rows_over_it_is_unknown() {
    let log = "2027-01-01T08:00:00Z  WARN garden::hose: the hose is closed";
    let broken =
        format!("⏺ connection refused\n\n{RULE}\ntcode> {log}\n{log}\n   0: garden::hose\n{log}\n");
    assert_eq!(state(&broken), ActivityState::Unknown);
    let ruled = format!("{broken}{RULE}\n garden  idle\n");
    assert_eq!(state(&ruled), ActivityState::Unknown);
}
