//! Knows a dialog or a view of Claude Code by its frame and key hints (#14600).
//!
//! Why: every version brings dialogs with other texts. One that is not known
//! must still set `blocked_prompt`, and a quoted one must not.
//! What: [`open_dialog`] and [`transcript_view`] read a screen without an open
//! input box, [`is_view`] and [`may_choose`] the rows under an open one.
//! Test: `rules_tests.rs`.

use super::prompt::{Footer, MENU_HINTS, Menu, is_key, numbered_options, plain_options};
use super::screen::{Frame, filled, is_divider, is_rule, opens_block, widest};

/// Rows the key hints of a dialog can take in a narrow pane.
const HINT_ROWS: usize = 3;

/// The dialog or view the screen ends with, whatever it says (#14600).
///
/// Why: Claude Code draws every dialog in one frame, in the place of the input
/// box, so a dialog that nobody has seen yet is known by its frame.
/// What: only for a screen without an open input box. The frame: a rule in
/// column 0, then only indented rows (or a dashed row), none wider than the
/// rule; a second rule may close it. The dialog waits for a person when a `❯`
/// marks a row and key hints or the options end it, or when, under a title, the
/// hints name `enter` or `space`, or name `esc` with a blank row above the rule.
/// With the rule off the top of the capture, a `❯` and an `esc` hint are needed,
/// and no indented rule may stand in it, which a quoted dialog has. Other output
/// under the hints means a quoted dialog. A dialog that only shows something,
/// right under an input box that may still be open, gives `None`.
/// Test: `a_dialog_is_known_by_its_frame`, `a_quoted_dialog_is_not_blocked`,
/// `a_view_in_the_place_of_the_input_box_is_blocked`.
pub(super) fn open_dialog(rows: &[String]) -> Option<Menu<'_>> {
    let (rows, top) = to_last_hint(rows)?;
    let start = top.map_or(0, |i| i + 1);
    let dialog = &rows[start..];
    let own = |r: &String| r.is_empty() || r.starts_with(' ') || is_divider(r);
    if !dialog.last()?.starts_with(' ') || !dialog.iter().all(own) {
        return None;
    }
    let mut width = widest(dialog);
    if let Some(top) = top {
        let rule = widest(&rows[top..start]);
        if width > rule {
            return None;
        }
        width = rule;
    }
    let hints = key_hints(dialog, width);
    let names = |keys: &[&str]| hints.iter().any(|h| keys.iter().any(|k| h.has(k)));
    let marked = dialog.iter().rposition(|r| {
        r.trim_start()
            .strip_prefix('❯')
            .is_some_and(|t| !t.trim().is_empty())
    });
    let Some(top) = top else {
        let quoted = dialog.iter().any(|r| is_rule(r));
        let first = marked.filter(|_| names(&["esc"]) && !quoted)?;
        return Some(Menu {
            rows,
            first: first_option(rows, 0).map_or(first, |(first, _)| first),
        });
    };
    let chooses = names(&["enter", "space", "return"]);
    let shows = hints.is_empty() || only_shows(&hints) || (marked.is_none() && !chooses);
    if shows && ends_with_open_box(&rows[..top]) {
        return None;
    }
    let Some(marked) = marked else {
        // Hints alone have no title over them. Without an option, the last row
        // of the hints stands for it.
        let last_gap = dialog.iter().rposition(|r| r.trim().is_empty())?;
        let titled = filled(&dialog[..last_gap]).next().is_some();
        let parted = top == 0 || rows[top - 1].trim().is_empty();
        let view = parted && names(&["esc"]);
        return (titled && (chooses || view)).then_some(Menu {
            rows,
            first: rows.len() - 1,
        });
    };
    let options = first_option(rows, start);
    if hints.is_empty() {
        let (_, last) = options?;
        if !matches!(Footer::of(rows, last), Some(Footer::Empty)) {
            return None;
        }
    }
    Some(Menu {
        rows,
        first: options.map_or(start + marked, |(first, _)| first),
    })
}

/// `rows` down to the last row of the dialog they may end with, without the rule
/// that closes it, and the row of the rule in column 0 that starts it.
fn to_last_hint(rows: &[String]) -> Option<(&[String], Option<usize>)> {
    let is_top = |r: &String| r.starts_with('─') && is_rule(r);
    let filled_to = |rows: &[String]| Some(rows.iter().rposition(|r| !r.trim().is_empty())? + 1);
    let mut end = filled_to(rows)?;
    if is_top(&rows[end - 1]) {
        end = filled_to(&rows[..end - 1])?;
    }
    let rows = &rows[..end];
    Some((rows, rows.iter().rposition(is_top)))
}

/// Claude Code's transcript view (`ctrl+o`): whether its footer says that a turn
/// runs, and the conversation above it. `None` when another screen is shown
/// (#14600).
///
/// Why: the view takes the place of the input box, but it is the conversation in
/// another form, so it is never blocked.
/// What: known by its own footer only, so that the same words in the
/// conversation hide no dialog: the last filled row, right under a plain rule as
/// wide as the screen's widest row. It starts with `working · ` while a turn
/// runs. A form that no capture shows is not known.
/// Test: `a_real_transcript_view_is_done_or_working`,
/// `the_transcript_view_is_never_blocked`,
/// `the_words_of_the_transcript_view_hide_no_dialog`.
pub(super) fn transcript_view(rows: &[String]) -> Option<(bool, &[String])> {
    let last = rows.iter().rposition(|r| !r.trim().is_empty())?;
    let top = last.checked_sub(1)?;
    let rule = &rows[top];
    if !is_rule(rule) || rule.chars().any(|c| c != '─') || rule.chars().count() < widest(rows) {
        return None;
    }
    let footer = rows[last].strip_prefix("  ")?;
    let running = footer.strip_prefix("working · ");
    let words = running.unwrap_or(footer);
    words
        .starts_with("Showing detailed transcript")
        .then_some((running.is_some(), &rows[..top]))
}

/// The first and last option of the lowest menu that starts at or under `start`.
fn first_option(rows: &[String], start: usize) -> Option<(usize, usize)> {
    [numbered_options(rows), plain_options(rows)]
        .into_iter()
        .flatten()
        .find(|(first, _)| *first >= start)
}

/// Whether `rows` end with an input box and its footer, so that the box may
/// still be open.
fn ends_with_open_box(rows: &[String]) -> bool {
    Frame::of(rows).is_some_and(|f| !f.below.iter().any(|r| opens_block(r)))
}

/// A key hint: `esc to cancel`, `←/esc to go back`, `press enter to confirm`.
struct Hint {
    /// The keys, in small letters.
    keys: Vec<String>,
    /// The first word of what they do.
    does: String,
}

impl Hint {
    /// Reads one hint. `esc to interrupt` and `x to stop` act on a running turn
    /// or task, so they are none.
    fn parse(text: &str) -> Option<Self> {
        let text = text.to_lowercase();
        let mut words = text.split_whitespace();
        let mut keys = Vec::new();
        loop {
            match words.next()? {
                "to" => break,
                "press" | "double" | "then" | "or" => {}
                word => keys.extend(keys_of(word)?),
            }
        }
        let does = words.next()?.to_owned();
        let running = matches!(does.as_str(), "interrupt" | "stop");
        (!keys.is_empty() && !running).then_some(Self { keys, does })
    }

    fn has(&self, key: &str) -> bool {
        self.keys.iter().any(|k| k == key)
    }
}

/// The keys that `word` names: `esc`, `←/→`, `ctrl+x`, `a`; else `None`.
fn keys_of(word: &str) -> Option<Vec<String>> {
    let is_arrow = |c: char| matches!(c, '←' | '→' | '↑' | '↓');
    let names_one = |key: &str| {
        let mut chars = key.chars();
        let single = chars.next().filter(|_| chars.next().is_none());
        is_key(key)
            || ["up", "down", "left", "right", "backspace", "delete"].contains(&key)
            || (!key.is_empty() && key.chars().all(is_arrow))
            || single.is_some_and(|c| c.is_alphanumeric() || c == '?')
    };
    let word = word.trim_end_matches(',');
    if word == "/" {
        return Some(vec![word.to_owned()]);
    }
    word.split('/')
        .map(|key| if key == "escape" { "esc" } else { key })
        .map(|key| names_one(key).then(|| key.to_owned()))
        .collect()
}

/// The key hints in the last rows of a dialog that is `width` wide.
///
/// What: hints are parted by ` · `. A row belongs to the hints above it only
/// when it did not fit there; a short row under them is other output, and so is
/// text after `esc to cancel`.
/// Test: `key_hints_of_any_wording_are_read`, `a_quoted_dialog_is_not_blocked`.
fn key_hints(rows: &[String], width: usize) -> Vec<Hint> {
    let Some(mut from) = rows.len().checked_sub(1) else {
        return Vec::new();
    };
    while from > 0 && rows.len() - from < HINT_ROWS && !rows[from - 1].trim().is_empty() {
        let next = rows[from].trim().split(" · ").next().unwrap_or_default();
        // The separator takes 3 columns, and a dialog keeps up to 3 free.
        if widest(&rows[from - 1..from]) + next.chars().count() + 6 <= width {
            break;
        }
        from -= 1;
    }
    let text: Vec<&str> = rows[from..].iter().map(|r| r.trim()).collect();
    let text = text.join(" ").to_lowercase();
    let other = text.split(" · ").any(|hint| {
        let hint = hint.strip_prefix("press ").unwrap_or(hint);
        let does = hint.strip_prefix("esc to ").unwrap_or_default();
        let whole = ["cancel ", "close ", "exit ", "skip "];
        does.starts_with("interrupt")
            || does.starts_with("stop")
            || (from + 1 < rows.len() && whole.iter().any(|w| does.starts_with(w)))
    });
    if other {
        return Vec::new();
    }
    text.split(" · ").filter_map(Hint::parse).collect()
}

/// Whether a key takes a choice: `enter to apply`, but not `enter to view`.
fn takes_choice(hints: &[Hint]) -> bool {
    let is_choice = |h: &Hint| ["enter", "return", "space"].iter().any(|k| h.has(k));
    hints.iter().any(|h| is_choice(h) && h.does != "view")
}

/// Whether the hints belong to a view or a list that is only looked at.
fn only_shows(hints: &[Hint]) -> bool {
    let shows = |h: &Hint| {
        (h.has("enter") && h.does == "view")
            || (h.has("esc") && matches!(h.does.as_str(), "close" | "hide" | "go"))
    };
    hints.iter().any(shows) && !takes_choice(hints)
}

/// Whether the rows under an open input box are a view or a list that is only
/// looked at. It asks nothing, so the rest of the screen decides (#14600).
/// Test: `a_view_beside_an_open_input_box_decides_nothing`.
pub(super) fn is_view(below: &[String], width: usize) -> bool {
    let end = below.iter().rposition(|r| !r.trim().is_empty());
    let rows = &below[..end.map_or(0, |i| i + 1)];
    let asks = |r: &String| {
        let row = r.to_lowercase();
        row.ends_with('?') || MENU_HINTS.iter().any(|h| row.contains(h))
    };
    only_shows(&key_hints(rows, width))
        && numbered_options(rows).is_none()
        && !rows.iter().any(asks)
}

/// Whether the rows under an open input box may be a dialog that no other rule
/// knows: its hints take a choice and name `esc`. A hint without `esc`, such as
/// `enter to send`, belongs to the input box.
/// Test: `a_choice_beside_an_open_input_box_is_never_settled`.
pub(super) fn may_choose(below: &[String], width: usize) -> bool {
    let end = below.iter().rposition(|r| !r.trim().is_empty());
    let hints = key_hints(&below[..end.map_or(0, |i| i + 1)], width);
    takes_choice(&hints) && hints.iter().any(|h| h.has("esc"))
}

/// Whether `rows` end with a list that is only looked at, in a frame of its own
/// right under an input box. The box may still be open, and then the list
/// decides nothing; or it is old, and the list took its place.
/// Test: `a_view_beside_an_open_input_box_decides_nothing`.
pub(super) fn is_view_under_box(rows: &[String]) -> bool {
    let Some((rows, Some(top))) = to_last_hint(rows) else {
        return false;
    };
    is_view(&rows[top + 1..], widest(&rows[top..=top])) && ends_with_open_box(&rows[..top])
}
