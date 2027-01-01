//! Tool-call markup the model wrote as text never reaches an answer (#14169).
//!
//! Why: a local model whose server runs no tool-call parser writes its call
//! as text (`<tool_call>`, `<function=NAME>`). The agent loop sees no native
//! call, ends, and the markup became the owner's answer, with a step that
//! never ran.
//! What: [`stripped`] removes each `<tool_call>` block and each bare
//! `<function=` block (to its closing tag, else to the end), matched without
//! case. When it removed anything, the answer ends with [`STEP_NOT_RUN`]; an
//! answer that held only markup becomes that line alone. Text with no markup
//! is returned unchanged.
//! Test: `super::tests::tool_markup_tests` — the whole module.

/// The line an answer gets when call markup was removed from it.
pub const STEP_NOT_RUN: &str = "A tool step in this reply did not run: the model wrote the \
                                call as text instead of making it, so nothing was done.";

/// The opening and closing tags of each removed block, lowercase.
const BLOCKS: [(&str, &str); 2] = [
    ("<tool_call>", "</tool_call>"),
    ("<function=", "</function>"),
];

/// `answer` without tool-call markup; [`STEP_NOT_RUN`] appended when any was
/// removed, or alone when nothing else is left.
///
/// Why: see the module doc. What: each block in [`BLOCKS`] order, so a
/// `<function=` inside a `<tool_call>` goes with its wrapper. Blank lines left
/// by a removal are collapsed to one.
/// Test: `super::tests::tool_markup_tests::markup_after_prose_is_removed_and_the_step_named`,
/// `super::tests::tool_markup_tests::an_answer_of_markup_only_becomes_the_not_run_line`,
/// `super::tests::tool_markup_tests::an_answer_without_markup_is_unchanged`.
pub fn stripped(answer: &str) -> String {
    let mut text = answer.to_string();
    let mut removed = false;
    for (open, close) in BLOCKS {
        while let Some(cut) = remove_first(&text, open, close) {
            text = cut;
            removed = true;
        }
    }
    if !removed {
        return answer.to_string();
    }
    let kept = collapse_blank_lines(&text);
    if kept.is_empty() {
        return STEP_NOT_RUN.to_string();
    }
    format!("{kept}\n\n{STEP_NOT_RUN}")
}

/// `text` with its first `open`..`close` block removed (to the end when
/// unclosed); `None` when `open` does not occur. ASCII case is ignored, and
/// ASCII lowercasing keeps byte offsets, so the cut is on char boundaries.
fn remove_first(text: &str, open: &str, close: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let start = lower.find(open)?;
    let end = lower[start..]
        .find(close)
        .map_or(text.len(), |at| start + at + close.len());
    Some(format!("{}{}", &text[..start], &text[end..]))
}

/// `text` trimmed, each line's trailing space cut, and runs of blank lines
/// collapsed to one.
fn collapse_blank_lines(text: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in text.lines().map(str::trim_end) {
        if line.is_empty() && out.last().is_none_or(|l| l.is_empty()) {
            continue;
        }
        out.push(line);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out.join("\n").trim().to_string()
}
