//! The arrival gate over a model reply, and the final pass over the settled
//! answer (#14017).
//!
//! Why: #14017 criteria 1 and 3 — on an arrival turn no time, margin or
//! verdict reaches the owner, a draft or the turn log unless the calculation
//! produced it. The gate only withholds and fills slots; it never rewrites a
//! sentence (ruling 1), and every unsure case withholds.
//! What: [`settle`] runs first on the raw model text; [`final_pass`] runs on
//! the settled answer, after the steps that can add text. Both read the
//! turn's [`TurnTime`]; a turn with no basis passes through byte for byte.
//! Test: `super::super::tests::time_math_gate` — the gate tests.

use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::sentence_spans;
use super::turn::{Basis, CLOCK, TurnTime, normalized_clock};

/// What a withheld clock time becomes.
pub(crate) const TIME_WITHHELD: &str = "[time withheld]";

/// What a withheld sentence becomes.
pub(crate) const SENTENCE_WITHHELD: &str = "[sentence withheld]";

/// The start of the line that says what was withheld.
pub(crate) const WITHHELD_NOTE: &str = "Withheld before showing:";

/// The arrival line slot as the model writes it.
const ARRIVAL_SLOT: &str = "{{ARRIVAL}}";

/// A slot as the model writes it: `{{NAME}}`.
pub(crate) static SLOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{([A-Z_]+)\}\}").expect("the slot pattern compiles"));

/// The closed list of verdict and margin terms (rule 4b).
pub(crate) static TERMS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:late|early|on time|in time|to spare|behind|make it)\b|\b[0-9]+[ -]*(?:minutes?|mins?)\b",
    )
    .expect("the verdict terms pattern compiles")
});

/// A line that holds a draft or a message to someone.
static DRAFT_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bdraft\b|\b(?:text|message|sms|email|reply|note)\s*:")
        .expect("the draft line pattern compiles")
});

/// What one pass withheld.
#[derive(Debug, Default)]
struct Withheld {
    /// Clock times and unfillable slots.
    times: usize,
    /// Of those, the ones in a draft line.
    draft_times: usize,
    /// Whole sentences.
    sentences: usize,
}

impl Withheld {
    /// Whether anything was withheld.
    fn any(&self) -> bool {
        self.times + self.sentences > 0
    }

    /// Count one withheld time, in a draft line or not.
    fn time(&mut self, draft: bool) {
        self.times += 1;
        if draft {
            self.draft_times += 1;
        }
    }

    /// The line saying what was withheld (ruling 2).
    fn note(&self) -> String {
        let count =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut parts = Vec::new();
        if self.times > 0 {
            parts.push(count(self.times, "time", "times"));
        }
        if self.sentences > 0 {
            parts.push(count(self.sentences, "sentence", "sentences"));
        }
        let draft = match self.draft_times {
            0 => String::new(),
            n => format!(" ({n} in a draft or message)"),
        };
        format!(
            "{WITHHELD_NOTE} {} that did not come from the arrival calculation{draft}. The \
             engine's computed line is the one to use.",
            parts.join(" and ")
        )
    }
}

/// Whether `line` is a draft or message line: a blockquote, or a line naming
/// a draft or a `text:`, `message:` or similar label.
/// Test: `super::super::tests::time_math_gate::a_barred_slot_in_a_draft_is_withheld`.
pub(crate) fn is_draft_line(line: &str) -> bool {
    line.trim_start().starts_with('>') || DRAFT_LINE.is_match(line)
}

/// `line` with every clock whose compared form is not in `keep` withheld.
fn withhold_clocks(line: &str, keep: &[String], draft: bool, w: &mut Withheld) -> String {
    CLOCK
        .replace_all(line, |c: &Captures<'_>| {
            if keep.contains(&normalized_clock(&c[0])) {
                c[0].to_string()
            } else {
                w.time(draft);
                TIME_WITHHELD.to_string()
            }
        })
        .into_owned()
}

/// The list and quote marks that open `span`: kept when the span is withheld.
fn leading_marks(span: &str) -> &str {
    let rest = span.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '>' | '-' | '#'));
    &span[..span.len() - rest.len()]
}

/// `line` with every sentence that holds a verdict or margin term outside a
/// slot withheld whole (rule 4b).
fn withhold_sentences(line: &str, w: &mut Withheld) -> String {
    let mut out = String::with_capacity(line.len());
    for (i, span) in sentence_spans(line).into_iter().enumerate() {
        if !TERMS.is_match(&SLOT.replace_all(span, " ")) {
            out.push_str(span);
            continue;
        }
        w.sentences += 1;
        if i == 0 {
            out.push_str(leading_marks(span));
        }
        out.push_str(SENTENCE_WITHHELD);
        out.push_str(&span[span.trim_end().len()..]);
    }
    out
}

/// `line` with every slot filled from `time`; a slot this turn cannot fill
/// in this line is withheld.
fn fill_slots(line: &str, time: &TurnTime, draft: bool, w: &mut Withheld) -> String {
    SLOT.replace_all(line, |c: &Captures<'_>| {
        time.slot_value(&c[1], draft).unwrap_or_else(|| {
            w.time(draft);
            TIME_WITHHELD.to_string()
        })
    })
    .into_owned()
}

/// The model's `raw` reply after the arrival gate.
///
/// Why: #14017 — the model's text never supplies an arrival time, a margin
/// or a verdict; the calculation does.
/// What: with no basis, `raw` unchanged. Otherwise, line by line: (a) every
/// clock outside a slot is withheld unless it equals a computed clock
/// (ruling 2); (b) on an arrival or unclear turn, a sentence with a verdict
/// or margin term outside a slot is withheld whole; (c) the slots are filled,
/// with the owner's own clocks barred in a draft line (ruling 5). (d) The
/// engine line goes first when `{{ARRIVAL}}` is absent, and (e) a note says
/// what was withheld. A words-only turn that withheld nothing is unchanged.
/// Test: `super::super::tests::time_math_gate::the_opposing_reply_states_no_impossible_time`,
/// `super::super::tests::time_math_gate::a_question_clock_is_not_exempt`,
/// `super::super::tests::time_math_gate::on_time_with_a_wrong_draft_eta_is_withheld`,
/// `super::super::tests::time_math::a_reply_without_the_arrival_slot_gets_the_engine_line_first`.
pub(crate) fn settle(raw: &str, time: &TurnTime) -> String {
    let Some(basis) = time.basis() else {
        return raw.to_string();
    };
    let keep = time.computed_clocks();
    let verdicts = matches!(basis, Basis::Arrival(_) | Basis::Unclear(_));
    let mut w = Withheld::default();
    let mut lines = Vec::new();
    for line in raw.split('\n') {
        let draft = is_draft_line(line);
        let line = withhold_clocks(line, &keep, draft, &mut w);
        let line = if verdicts {
            withhold_sentences(&line, &mut w)
        } else {
            line
        };
        lines.push(fill_slots(&line, time, draft, &mut w));
    }
    // #14017: an arrival word alone, with nothing withheld, stated no time.
    if time.words_only() && !w.any() {
        return raw.to_string();
    }
    let body = lines.join("\n");
    let mut out = String::with_capacity(body.len() + 160);
    if !raw.contains(ARRIVAL_SLOT)
        && let Some(line) = time.engine_line()
    {
        out.push_str(&line);
        if !body.trim().is_empty() {
            out.push_str("\n\n");
        }
    }
    out.push_str(&body);
    if w.any() {
        out.push_str("\n\n");
        out.push_str(&w.note());
    }
    out
}

/// The settled `answer` with every clock the gate could not have put there
/// withheld.
///
/// Why: #14017 — the settle steps after the gate can add text, and the
/// drafts, the turn log and the thread file are built from the result.
/// What: with no basis, `answer` unchanged. Otherwise every clock that is
/// not a value a slot of this turn can fill in that line
/// ([`TurnTime::fillable_clocks`]) is withheld, and a note says so.
/// Test: `super::super::tests::time_math_gate::a_clock_added_after_checked_answer_is_withheld_by_the_final_pass`,
/// `super::super::tests::time_math_gate::drafts_are_built_from_the_gated_reply`,
/// `super::super::tests::time_math_gate::a_thread_ask_gets_the_same_gate`.
pub(crate) fn final_pass(answer: &str, time: &TurnTime) -> String {
    if !time.is_active() {
        return answer.to_string();
    }
    let mut w = Withheld::default();
    let lines: Vec<String> = answer
        .split('\n')
        .map(|line| {
            let draft = is_draft_line(line);
            withhold_clocks(line, &time.fillable_clocks(draft), draft, &mut w)
        })
        .collect();
    if !w.any() {
        return answer.to_string();
    }
    format!("{}\n\n{}", lines.join("\n"), w.note())
}
