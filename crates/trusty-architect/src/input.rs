//! The input-box state contract and the send path that enforces it.

use std::fmt;
use std::str::FromStr;

use crate::classify::matchers::strip_sgr;
use crate::error::SendError;
use crate::pystr::{is_digit, is_space, splitlines, strip};
use crate::tmux::{Keys, PaneId, Tmux, send_keys};

/// What a Claude Code pane's input box (the last `❯` line) holds.
///
/// Why: Claude Code draws an auto-generated next-prompt suggestion in dim text,
/// which a plain capture shows exactly like a human's draft. The Architect must
/// never submit or overwrite a draft.
/// What: the states `input-state.py` reports, under the same names
/// (`no-prompt`, `empty`, `suggestion`, `busy`, `typed`, `poll`). [`classify_input`]
/// is the parity port of the script's box classifier, [`classify_turn`] of its
/// `classify_turn` (adds `busy`); [`crate::input_state_for_send`] is the
/// fail-closed reading `send_guarded` takes (#9171 A2).
/// Test: `input_state_names_round_trip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputState {
    /// No `❯` line on screen: not at a prompt.
    NoPrompt,
    /// The box is empty.
    Empty,
    /// The box holds only a dim auto-suggestion, which typing replaces.
    Suggestion,
    /// The box is empty or holds a suggestion while a turn runs: text typed
    /// now queues behind the turn. Only [`classify_turn`] reports it (#12433).
    Busy,
    /// The box holds text someone typed.
    Typed,
    /// The box holds only a poller wake line, left stale by an interrupted
    /// wake (the deployed `input-state.py`, MB1595). Never sent over.
    Poll,
}

impl InputState {
    /// Every state, in the order `input-state.py` documents them.
    pub const ALL: [Self; 6] = [
        Self::NoPrompt,
        Self::Empty,
        Self::Suggestion,
        Self::Busy,
        Self::Typed,
        Self::Poll,
    ];

    /// The name `input-state.py` prints for this state.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoPrompt => "no-prompt",
            Self::Empty => "empty",
            Self::Suggestion => "suggestion",
            Self::Busy => "busy",
            Self::Typed => "typed",
            Self::Poll => "poll",
        }
    }

    /// True when keys may be sent: the box is `empty` or holds a `suggestion`.
    ///
    /// Same rule as `fleet-poll.py`'s `box not in ("empty", "suggestion")`.
    pub fn accepts_input(self) -> bool {
        matches!(self, Self::Empty | Self::Suggestion)
    }
}

impl fmt::Display for InputState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A name that is none of the [`InputState`] names.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown input-box state {0:?}")]
pub struct UnknownInputState(pub String);

impl FromStr for InputState {
    type Err = UnknownInputState;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|s| s.as_str() == name)
            .ok_or_else(|| UnknownInputState(name.to_owned()))
    }
}

/// `input-state.py`'s `classify`: the state and text of the last `❯` row.
///
/// Why: the A2 parity port of the prototype classifier (#9171), kept exact so
/// `parse_pane`'s `box` and `box_text` fields match the Python byte for byte.
/// What: no `❯` row is `NoPrompt`; otherwise the text after the first `❯` on
/// the last such row, SGR escapes removed and stripped, is `Empty` when blank,
/// `Suggestion` when the raw row carries dim (`ESC[2m`), else `Typed`. It reads
/// one row only and does not check that the row is the input box; use
/// [`crate::input_state_for_send`] before sending keys. It never reports
/// `Busy`; [`classify_turn`] does.
/// Test: `test_input_box_classifier_is_input_states`,
/// `input_state_matches_python_goldens`.
pub fn classify_input(capture: &str) -> (InputState, String) {
    let Some(last) = splitlines(capture)
        .into_iter()
        .rev()
        .find(|l| l.contains('❯'))
    else {
        return (InputState::NoPrompt, String::new());
    };
    let raw = last.split_once('❯').map_or("", |(_, r)| r);
    let text = strip(&strip_sgr(raw)).to_owned();
    let state = if text.is_empty() {
        InputState::Empty
    } else if raw.contains("\u{1b}[2m") {
        InputState::Suggestion
    } else if is_poll_line(capture) {
        InputState::Poll
    } else {
        InputState::Typed
    };
    (state, text)
}

/// `input-state.py`'s `classify_turn`: [`classify_input`], with `empty` and
/// `suggestion` read as [`InputState::Busy`] while a turn runs.
///
/// Why: #12433: a box drawn under a running turn reads empty, and a
/// line typed into it queues behind the turn instead of submitting. The
/// `input-state` verb and the rc-lib ports read this state, never the bare box.
/// What: `typed` and `poll` keep their state (typed text is never overwritten);
/// `empty` and `suggestion` become `busy` when [`turn_running`] holds.
/// Test: `input_state_turn_matches_checkout_golden`,
/// `a_running_turn_reads_busy_never_empty`.
pub fn classify_turn(capture: &str) -> (InputState, String) {
    let (state, text) = classify_input(capture);
    if state.accepts_input() && turn_running(capture) {
        return (InputState::Busy, text);
    }
    (state, text)
}

/// `input-state.py`'s `turn_running`: "esc to interrupt" on or below the
/// last `❯` row, or the nearest column-0 row above it (past blank, indented
/// and rule rows) is a status line: a spinner glyph, a space, and a `…`.
/// Test: `turn_running_reads_the_status_line_above_the_box`,
/// `input_state_turn_matches_checkout_golden`.
pub(crate) fn turn_running(capture: &str) -> bool {
    let plain: Vec<String> = splitlines(capture).into_iter().map(strip_sgr).collect();
    let Some(idx) = plain.iter().rposition(|l| l.contains('❯')) else {
        return false;
    };
    if plain[idx..].iter().any(|l| l.contains("esc to interrupt")) {
        return true;
    }
    for l in plain[..idx].iter().rev() {
        let first = l.chars().next();
        if strip(l).is_empty() || first.is_some_and(is_space) || l.contains('─') {
            continue;
        }
        let mut c = l.chars();
        let glyph = c.next().is_some_and(|g| "·✢✳✶✻✽*∗".contains(g));
        return glyph && c.next() == Some(' ') && l.contains('…');
    }
    false
}

/// `box_text(capture)`: the last `❯` row's text after the glyph, plus the
/// wrapped rows below it up to a blank or rule row, SGR removed, joined.
fn box_text(capture: &str) -> String {
    let lines = splitlines(capture);
    let Some(last) = lines.iter().rposition(|l| l.contains('❯')) else {
        return String::new();
    };
    let first = strip_sgr(lines[last]);
    let mut out = first.split_once('❯').map_or("", |(_, r)| r).to_owned();
    for l in &lines[last + 1..] {
        let plain = strip_sgr(l);
        if strip(&plain).is_empty() || plain.contains('─') {
            break;
        }
        out.push_str(&plain);
    }
    out
}

/// `is_poll_line`: the whole box, whitespace removed, is the wake line
/// `^\[poll\d\d:\d\dZ\]\d+(?:newalerts|alertsneedyou|alertneedsyou)(?:\(\d+logged\))?->\S`.
fn is_poll_line(capture: &str) -> bool {
    let c: Vec<char> = box_text(capture)
        .chars()
        .filter(|x| *x != '\u{a0}' && !is_space(*x))
        .collect();
    let lit = |i: usize, t: &str| -> Option<usize> {
        let t: Vec<char> = t.chars().collect();
        (c.get(i..i + t.len()) == Some(&t[..])).then_some(i + t.len())
    };
    let digit = |i: usize| c.get(i).is_some_and(|x| is_digit(*x)).then_some(i + 1);
    let digits = |i: usize| {
        let mut j = i;
        while c.get(j).is_some_and(|x| is_digit(*x)) {
            j += 1;
        }
        (j > i).then_some(j)
    };
    let head = lit(0, "[poll")
        .and_then(digit)
        .and_then(digit)
        .and_then(|i| lit(i, ":"))
        .and_then(digit)
        .and_then(digit)
        .and_then(|i| lit(i, "Z]"))
        .and_then(digits);
    let Some(i) = head else {
        return false;
    };
    let Some(i) = ["newalerts", "alertsneedyou", "alertneedsyou"]
        .iter()
        .find_map(|w| lit(i, w))
    else {
        return false;
    };
    let logged = lit(i, "(").and_then(digits).and_then(|j| lit(j, "logged)"));
    let arrow = |j: usize| lit(j, "->").is_some_and(|k| k < c.len());
    logged.is_some_and(arrow) || arrow(i)
}

/// An input-box reading taken by [`crate::input_state_for_send`], the only
/// reading [`send_guarded`] accepts.
///
/// Why: `send_guarded` took a bare [`InputState`], so a caller could hand it
/// [`classify_input`]'s reading, which reads a stale `❯` above a busy turn as
/// `empty` (#9171 A3a reconcile list, PR #9799).
/// What: wraps the state in a private field; outside this crate's tests the
/// only constructor is [`crate::input_state_for_send`].
/// Test: `send_guarded_refuses_typed_and_sends_on_empty`; the doctest on
/// [`send_guarded`] proves `classify_input`'s state does not type-check, and
/// the two below (`send_reading_is_single_use`) prove one reading cannot feed
/// two sends, by move or by clone.
///
/// ```compile_fail,E0382
/// // send_reading_is_single_use: a reading moves into its one send.
/// use trusty_architect::{FakeTmux, Keys, NamedKey, PaneId, input_state_for_send, send_guarded};
/// let pane = PaneId::parse("%1").unwrap();
/// let tmux = FakeTmux::new();
/// let reading = input_state_for_send("x");
/// let _ = send_guarded(&tmux, &pane, reading, Keys::Literal("x"));
/// let _ = send_guarded(&tmux, &pane, reading, Keys::Named(&[NamedKey::Enter]));
/// ```
///
/// ```compile_fail,E0599
/// // send_reading_is_single_use: a reading cannot be copied by clone.
/// use trusty_architect::{FakeTmux, Keys, PaneId, input_state_for_send, send_guarded};
/// let pane = PaneId::parse("%1").unwrap();
/// let reading = input_state_for_send("x");
/// let _ = send_guarded(&FakeTmux::new(), &pane, reading.clone(), Keys::Literal("x"));
/// ```
#[derive(Debug, PartialEq, Eq)]
// #9171 A3b-1: neither Copy nor Clone, so one reading authorises one send.
pub struct SendReading(InputState);

impl SendReading {
    pub(crate) fn new(state: InputState) -> Self {
        Self(state)
    }

    /// A reading built from `state` directly, for this crate's unit tests.
    #[cfg(test)]
    pub(crate) fn for_test(state: InputState) -> Self {
        Self(state)
    }

    /// The input-box state this reading carries.
    pub fn state(&self) -> InputState {
        self.0
    }

    /// True when keys may be sent: the box is `empty` or holds a `suggestion`.
    pub fn accepts_input(&self) -> bool {
        self.0.accepts_input()
    }
}

impl PartialEq<InputState> for SendReading {
    fn eq(&self, other: &InputState) -> bool {
        self.0 == *other
    }
}

impl fmt::Display for SendReading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What the re-read before the first key found (#12301).
///
/// Why: the usage probe logs `rc_send_cmd`'s skip reason byte for byte.
/// What: its text is that reason, the part after `SKIP send: `.
/// Test: `send_guarded_rereads_the_box_before_the_first_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recheck {
    /// The box no longer accepts input: `input=<state>`.
    Input(InputState),
    /// A capture failed, `input-state.py`'s `missing`: `input=missing`.
    Missing,
    /// `esc to interrupt` in the screen's last 15 lines: `turn running`.
    TurnRunning,
}

impl fmt::Display for Recheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(state) => write!(f, "input={state}"),
            Self::Missing => f.write_str("input=missing"),
            Self::TurnRunning => f.write_str("turn running"),
        }
    }
}

/// Lines `rc_send_cmd` searches for a running turn (`tail -n 15`).
const TURN_TAIL_LINES: usize = 15;

/// `rc_send_cmd`'s re-read (#12301): `None` when the box still accepts
/// input and no turn runs.
///
/// Why: #12301: a draft or a turn can appear between the caller's reading
/// and the first key; the prototype reads again and types nothing.
/// What: `_rc_box`: one `capture-pane -p -e`, read by [`classify_turn`]
/// (`input-state.py`) and then by [`crate::input_state_for_send`], so the
/// re-read is never looser than the caller's reading; then `_rc_cap`: one
/// `capture-pane -p -J -S -200`, whose last [`TURN_TAIL_LINES`] lines must
/// not hold `esc to interrupt`. A failed capture is [`Recheck::Missing`]
/// (fail closed; the script's `_rc_cap` reads a failure as no turn).
/// Test: `send_guarded_rereads_the_box_before_the_first_key`.
fn recheck<T: Tmux + ?Sized>(tmux: &T, pane: &PaneId) -> Option<Recheck> {
    let target = pane.as_target();
    let Ok(boxed) = tmux.run(&["capture-pane", "-t", target, "-p", "-e"]) else {
        return Some(Recheck::Missing);
    };
    let (state, _) = classify_turn(&boxed);
    if !state.accepts_input() {
        return Some(Recheck::Input(state));
    }
    let strict = crate::classify::input_state_for_send(&boxed);
    if !strict.accepts_input() {
        return Some(Recheck::Input(strict.state()));
    }
    let args = ["capture-pane", "-t", target, "-p", "-J", "-S", "-200"];
    let Ok(screen) = tmux.run(&args) else {
        return Some(Recheck::Missing);
    };
    let running = screen
        .lines()
        .rev()
        .take(TURN_TAIL_LINES)
        .any(|l| l.contains("esc to interrupt"));
    running.then_some(Recheck::TurnRunning)
}

/// Sends `keys` to `pane` only if its input box accepts input.
///
/// Why: a send into a box holding a draft submits or corrupts the draft. The
/// check belongs on the one path that sends, so no caller can skip it.
/// What: when `observed.accepts_input()` is false, returns
/// [`SendError::Refused`] and makes no tmux call. Otherwise it re-reads the
/// pane as `rc_send_cmd` does (`recheck`, #12301): a draft, a closed box
/// or a running turn found there is [`SendError::Changed`] and no key.
/// Else it runs one `send-keys` ([`Keys::Literal`] types text,
/// [`Keys::Named`] presses keys). `observed` must be read from the pane just
/// before the call.
/// Test: `send_guarded_refuses_typed_and_sends_on_empty`,
/// `send_guarded_rereads_the_box_before_the_first_key`; the doctests below
/// prove the unguarded `send_keys` is not public and that `classify_input`'s
/// reading is not accepted.
///
/// ```compile_fail,E0599
/// use trusty_architect::{FakeTmux, PaneId, Tmux};
/// let pane = PaneId::parse("%1").unwrap();
/// let _ = FakeTmux::new().send_keys(&pane, &["x"]);
/// ```
///
/// ```compile_fail,E0308
/// use trusty_architect::{FakeTmux, Keys, PaneId, classify_input, send_guarded};
/// let pane = PaneId::parse("%1").unwrap();
/// let (state, _) = classify_input("❯ ");
/// let _ = send_guarded(&FakeTmux::new(), &pane, state, Keys::Literal("x"));
/// ```
pub fn send_guarded<T: Tmux + ?Sized>(
    tmux: &T,
    pane: &PaneId,
    observed: SendReading,
    keys: Keys<'_>,
) -> Result<(), SendError> {
    if !observed.accepts_input() {
        return Err(SendError::Refused {
            pane: pane.to_string(),
            state: observed.state(),
        });
    }
    // #12301: port `rc_send_cmd`'s re-read; a change since `observed` types nothing.
    if let Some(reason) = recheck(tmux, pane) {
        return Err(SendError::Changed {
            pane: pane.to_string(),
            reason,
        });
    }
    send_keys(tmux, pane, keys)?;
    Ok(())
}

/// Characters of `text` the echo check compares (as `self-clear.sh` checks).
const ECHO_PREFIX_CHARS: usize = 60;

/// Claude Code's placeholder for a collapsed bracketed paste.
const PASTE_PLACEHOLDER: &str = "[Pasted text #";

/// True when the input box in `capture` holds `text`, typed but not submitted.
///
/// Why: a burst typed into a busy Claude Code pane can lose its head, and an
/// Enter then submits only the tail (#10747). Every typed-then-Enter path
/// checks the box with this one predicate before pressing Enter.
/// What: the box text (`box_text`: the `❯` row plus its wrapped rows),
/// whitespace removed, starts with the first [`ECHO_PREFIX_CHARS`] characters
/// of `text`'s first line, whitespace removed; or the box starts with Claude
/// Code's `[Pasted text #N ...]` placeholder for a collapsed paste. An empty
/// `text` never matches.
/// Test: `box_holds_text_accepts_echo_and_placeholder_and_rejects_a_tail`,
/// `box_holds_text_accepts_a_word_wrapped_echo`.
pub fn box_holds_text(capture: &str, text: &str) -> bool {
    let want: String = text
        .trim_start()
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(ECHO_PREFIX_CHARS)
        .filter(|c| !c.is_whitespace())
        .collect();
    if want.is_empty() {
        return false;
    }
    // #12646: Claude Code word-wraps the box and indents each wrapped row, so
    // a long word near the row's end moves the head of `text` off the `❯`
    // row; compare the whole box with whitespace removed, not that row alone.
    let boxed = box_text(capture);
    let typed: String = boxed.chars().filter(|c| !c.is_whitespace()).collect();
    typed.starts_with(&want) || boxed.trim_start().starts_with(PASTE_PLACEHOLDER)
}

/// Types `text` into `pane` and submits it, each step guarded (#11365).
///
/// Why: `tm architect restart` types one resume line; after typing, the box
/// holds that line, so a second [`send_guarded`] for Enter would refuse.
/// What: [`send_guarded`] types `text` (or returns [`SendError::Changed`]
/// when its re-read finds the box changed, #12301); `settle` runs (the caller's echo
/// delay); one `capture-pane` must then show the box starting with the first
/// 60 characters of `text` or a paste placeholder ([`box_holds_text`]), else
/// [`SendError::NotEchoed`] and no Enter. Then Enter.
/// Test: `send_line_guarded_presses_enter_only_after_the_echo`.
pub fn send_line_guarded<T: Tmux + ?Sized>(
    tmux: &T,
    pane: &PaneId,
    observed: SendReading,
    text: &str,
    settle: impl FnOnce(),
) -> Result<(), SendError> {
    send_guarded(tmux, pane, observed, Keys::Literal(text))?;
    settle();
    let cap = tmux.run(&["capture-pane", "-e", "-p", "-t", pane.as_target()])?;
    // #10747: the echo check is shared with trusty-mpm's `session_send`.
    if !box_holds_text(&cap, text) {
        return Err(SendError::NotEchoed {
            pane: pane.to_string(),
        });
    }
    send_keys(tmux, pane, Keys::Named(&[crate::NamedKey::Enter]))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn send_line_guarded_presses_enter_only_after_the_echo() -> Result<(), crate::TmuxError> {
        use crate::{ScriptedTmux, input_state_for_send};
        let pane = PaneId::parse("%7")?;
        let empty = input_state_for_send("out\n────────────\n❯ \n────────────\n");
        assert!(empty.accepts_input(), "fixture box must read empty");
        // #12301: the first two captures are `send_guarded`'s re-read.
        let idle = "out\n────────────\n❯ \n────────────\n";
        let echoed = ScriptedTmux::new()
            .fallback("send-keys", "")
            .script("capture-pane", idle)
            .script("capture-pane", idle)
            .script(
                "capture-pane",
                "out\n────────────\n❯ hello there\n────────────\n",
            );
        assert!(send_line_guarded(&echoed, &pane, empty, "hello there", || ()).is_ok());
        assert_eq!(echoed.sends().len(), 2, "{:?}", echoed.sends());
        let lost = ScriptedTmux::new()
            .fallback("send-keys", "")
            .fallback("capture-pane", idle);
        let empty = input_state_for_send("out\n────────────\n❯ \n────────────\n");
        let r = send_line_guarded(&lost, &pane, empty, "hello there", || ());
        assert!(matches!(r, Err(SendError::NotEchoed { .. })), "{r:?}");
        assert_eq!(lost.sends().len(), 1, "no Enter without the echo");
        Ok(())
    }

    use super::*;
    use crate::{NamedKey, ScriptedTmux};

    /// #12301: the caller read an empty box; the re-read before the first key
    /// finds a draft, a running turn or no capture. Each is `rc_send_cmd`'s
    /// return 2: [`SendError::Changed`] with its skip reason, and no key.
    /// Fails against pre-fix main, which typed on the caller's reading.
    #[test]
    fn send_guarded_rereads_the_box_before_the_first_key() -> Result<(), crate::TmuxError> {
        let pane = PaneId::parse("%1")?;
        let rule = "────────────";
        let idle = format!("out\n{rule}\n❯ \n{rule}\n");
        let draft = format!("out\n{rule}\n❯ half a thought\n{rule}\n");
        let spinner = format!("✶ Working… (3s)\n{rule}\n❯ \n{rule}\n");
        let above = format!("out\n  esc to interrupt\n{rule}\n❯ \n{rule}\n");
        let cases: [(&str, ScriptedTmux, Recheck); 4] = [
            (
                "draft",
                ScriptedTmux::new().script("capture-pane", &draft),
                Recheck::Input(InputState::Typed),
            ),
            (
                "turn status above the box",
                ScriptedTmux::new().script("capture-pane", &spinner),
                Recheck::Input(InputState::Busy),
            ),
            (
                "esc to interrupt in the tail",
                ScriptedTmux::new()
                    .script("capture-pane", &above)
                    .script("capture-pane", &above),
                Recheck::TurnRunning,
            ),
            (
                "failed capture",
                ScriptedTmux::new().fail("capture-pane", "can't find pane: %1"),
                Recheck::Missing,
            ),
        ];
        for (name, tmux, want) in cases {
            let tmux = tmux.fallback("send-keys", "");
            let r = send_guarded(
                &tmux,
                &pane,
                SendReading::for_test(InputState::Empty),
                Keys::Literal("/usage"),
            );
            assert!(
                matches!(r, Err(SendError::Changed { ref pane, reason }) if pane == "%1" && reason == want),
                "{name}: {r:?}"
            );
            assert!(tmux.sends().is_empty(), "{name}: {:?}", tmux.sends());
        }
        // Still idle at the re-read: the two captures, then the one key.
        let tmux = ScriptedTmux::new()
            .fallback("capture-pane", &idle)
            .fallback("send-keys", "");
        let r = send_guarded(
            &tmux,
            &pane,
            SendReading::for_test(InputState::Empty),
            Keys::Literal("/usage"),
        );
        assert!(r.is_ok(), "{r:?}");
        let calls = tmux.calls();
        assert_eq!(
            calls,
            [
                vec!["capture-pane", "-t", "%1", "-p", "-e"],
                vec!["capture-pane", "-t", "%1", "-p", "-J", "-S", "-200"],
                vec!["send-keys", "-t", "%1", "-l", "--", "/usage"],
            ]
        );
        assert_eq!(Recheck::Input(InputState::Typed).to_string(), "input=typed");
        assert_eq!(Recheck::TurnRunning.to_string(), "turn running");
        Ok(())
    }

    #[test]
    fn box_holds_text_accepts_echo_and_placeholder_and_rejects_a_tail() {
        let sent = "Please review the guard first, to avoid chasing the guard by trial edits.";
        let rule = "────────────";
        let full = format!("out\n{rule}\n❯ {sent}\n{rule}\n");
        assert!(box_holds_text(&full, sent));
        let pasted = format!("out\n{rule}\n❯ [Pasted text #1 +3 lines]\n{rule}\n");
        assert!(box_holds_text(&pasted, sent));
        let tail = format!("out\n{rule}\n❯ to avoid chasing the guard by trial edits.\n{rule}\n");
        assert!(!box_holds_text(&tail, sent), "a dropped head must not pass");
        let empty = format!("out\n{rule}\n❯ \n{rule}\n");
        assert!(!box_holds_text(&empty, sent));
        assert!(!box_holds_text(&full, "   "), "empty text never matches");
    }

    /// #12646: the incident text in an 80-column pane. Claude Code moved the
    /// 40-character SHA to an indented second row, so the `❯` row held only
    /// 38 of the 60 compared characters; pre-fix this read as not echoed.
    #[test]
    fn box_holds_text_accepts_a_word_wrapped_echo() {
        let sent = "[tm-trusty-tui] #12453 I1 merged: main \
                    8b18c9ba49b79eb0b8f45fc894d5f66824eee9a1 (PR #12628).";
        let rule = "────────────";
        let wrapped = format!(
            "out\n{rule}\n❯ [tm-trusty-tui] #12453 I1 merged: main\n  \
             8b18c9ba49b79eb0b8f45fc894d5f66824eee9a1 (PR #12628).\n{rule}\n"
        );
        assert!(box_holds_text(&wrapped, sent));
        let head_lost =
            format!("out\n{rule}\n❯ 8b18c9ba49b79eb0b8f45fc894d5f66824eee9a1\n{rule}\n");
        assert!(
            !box_holds_text(&head_lost, sent),
            "a dropped head must not pass"
        );
    }

    #[test]
    fn input_state_names_round_trip() {
        for state in InputState::ALL {
            assert_eq!(state.as_str().parse::<InputState>(), Ok(state));
            assert_eq!(state.to_string(), state.as_str());
        }
        assert_eq!(
            "Typed".parse::<InputState>(),
            Err(UnknownInputState("Typed".to_owned()))
        );
    }

    #[test]
    fn send_guarded_refuses_typed_and_sends_on_empty() -> Result<(), crate::TmuxError> {
        let pane = PaneId::parse("%261")?;
        let sent = [
            vec!["send-keys", "-t", "%261", "-l", "--", "/tm-fleet-check"],
            vec!["send-keys", "-t", "%261", "Enter"],
        ];
        let cases = [
            (InputState::Typed, false),
            (InputState::NoPrompt, false),
            (InputState::Empty, true),
            (InputState::Suggestion, true),
        ];
        for (state, sends) in cases {
            // #12301: the re-read before each send captures the pane, so the
            // fake draws an empty box and the check counts `send-keys` only.
            let fake = crate::ScriptedTmux::new()
                .fallback("capture-pane", "out\n────────────\n❯ \n────────────\n")
                .fallback("send-keys", "");
            // #9171 A3b-1: a reading is spent by its send, so each send gets
            // its own (the A3a version reused one Copy reading for both).
            let read = || SendReading::for_test(state);
            let typed = send_guarded(&fake, &pane, read(), Keys::Literal("/tm-fleet-check"));
            let entered = send_guarded(&fake, &pane, read(), Keys::Named(&[NamedKey::Enter]));
            if sends {
                assert!(
                    typed.is_ok() && entered.is_ok(),
                    "{state}: {typed:?} {entered:?}"
                );
                assert_eq!(fake.sends(), sent, "{state} must send exactly once each");
            } else {
                assert!(
                    matches!(
                        typed,
                        Err(SendError::Refused { ref pane, state: s }) if pane == "%261" && s == state
                    ),
                    "{state} must be refused, got {typed:?}"
                );
                assert!(fake.calls().is_empty(), "{state} must send nothing");
            }
        }
        Ok(())
    }
}
