//! The terminal view model: server JSON in, plain lines out (#12453 I6).
//!
//! Why: the terminal must show a thread the way the web page does, and that
//! has to be testable without a terminal. Nothing here knows ratatui.
//! What: [`turn_lines`] lays out one turn as the page's `renderTurn` does: the
//! owner's message (right), the assistant's meta line, one fold row "Worked
//! for <duration>" (its steps only when open), the produced files (a link,
//! a text file's first lines, an image's `[image] <name> <WxH>` row), then the
//! result prose. [`list_rows`] lays out the threads view: Projects (each
//! project, then its threads) or Threads (each parent, its children nested),
//! both newest first. [`clean`] removes control characters from server text,
//! so no reply can drive the terminal.
//! Test: `the_fixture_turn_renders_folded_then_open`,
//! `the_fixture_lists_by_project_and_by_parent` (`tests/tui_contract.rs`),
//! `view::tests`.

use super::model::{ProducedFile, ThreadSummary, Turn};

/// How a line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Owner,
    Meta,
    Fold,
    Step,
    File,
    Preview,
    Image,
    Result,
    Failure,
}

/// What a selectable line acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The fold row of the turn with this id; Enter opens or closes it.
    Fold(String),
    /// An image; a key opens this server path in the system viewer.
    Image(String),
}

/// One line of the transcript, before wrapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewLine {
    pub text: String,
    pub tone: Tone,
    /// The owner's side: drawn right-aligned.
    pub right: bool,
    /// A server path (`/api/...`) the line links to as an OSC-8 hyperlink.
    pub link: Option<String>,
    pub target: Option<Target>,
}

/// #12453 I7: what a turn stopped by Ctrl-C shows. The ask daemon stops at
/// its next turn boundary, so the model step running at Ctrl-C still ends.
pub const CANCEL_NOTE: &str = "cancelled — stops after the current model step";

/// #12453 I7: what a turn the server saved `interrupted` shows.
pub const INTERRUPTED_NOTE: &str = "interrupted — the model step then running was not stopped";

impl ViewLine {
    fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
            right: false,
            link: None,
            target: None,
        }
    }
}

/// Server text with every control character replaced by a space, tabs by four.
///
/// Why: a reply or file name holding an escape sequence must not reach the
/// terminal as one.
/// Test: `view::tests::control_characters_never_reach_the_terminal`.
pub fn clean(text: &str) -> String {
    text.chars()
        .flat_map(|c| match c {
            '\t' => vec![' '; 4],
            c if c.is_control() => vec![' '],
            c => vec![c],
        })
        .collect()
}

/// A duration as the page writes it: whole seconds, at least 1, then `Nm SSs`.
///
/// Test: `view::tests::durations_read_as_the_page_writes_them`.
pub fn took(ms: f64) -> String {
    let n = ((ms / 1000.0).round() as i64).max(1);
    if n < 60 {
        format!("{n}s")
    } else {
        format!("{}m {:02}s", n / 60, n % 60)
    }
}

/// How the project was chosen, in the page's words.
pub fn how(project_source: &str) -> &str {
    match project_source {
        "root" => "from a document folder",
        "assistant-default" => "the assistant's default",
        "manual" => "chosen by you",
        "unsorted" => "no folder or default",
        other => other,
    }
}

/// A server path the page would link: same-origin `/api/` paths only.
pub fn safe_path(url: &str) -> Option<&str> {
    (url.starts_with("/api/") && !url.chars().any(char::is_control)).then_some(url)
}

fn lines_of(text: &str, tone: Tone, indent: &str, out: &mut Vec<ViewLine>) {
    for line in clean_lines(text) {
        out.push(ViewLine::new(format!("{indent}{line}"), tone));
    }
}

fn clean_lines(text: &str) -> Vec<String> {
    text.trim_matches('\n').split('\n').map(clean).collect()
}

/// The fold row's text: "Worked for <duration>", "Worked", or "Working…" while streaming.
pub fn fold_label(turn: &Turn, open: bool) -> String {
    let mark = if open { "▾" } else { "▸" };
    let label = match turn.worked_ms {
        _ if turn.state == "open" => "Working…".to_string(),
        Some(ms) => format!("Worked for {}", took(ms)),
        None => "Worked".to_string(),
    };
    format!("{mark} {label}")
}

fn step_lines(turn: &Turn, out: &mut Vec<ViewLine>) {
    let mut tools = 0;
    for step in &turn.work {
        match step.kind.as_str() {
            "tool" | "running" => {
                tools += 1;
                let tail = match (step.kind.as_str(), step.ms) {
                    ("running", _) => " · running (content hidden)".to_string(),
                    (_, Some(ms)) => format!(" · done · {}", took(ms)),
                    _ => " · done".to_string(),
                };
                out.push(ViewLine::new(
                    format!("    Tool step {tools}{tail}"),
                    Tone::Step,
                ));
            }
            _ => lines_of(step.text.as_deref().unwrap_or(""), Tone::Step, "    ", out),
        }
    }
    if turn.work.is_empty() {
        out.push(ViewLine::new("    No tool steps reported", Tone::Step));
    }
}

/// The lines of one produced file: its link, then a text preview or the image row.
pub fn file_lines(file: &ProducedFile, out: &mut Vec<ViewLine>) {
    let path = safe_path(&file.url).map(str::to_string);
    let name = clean(&file.name);
    if file.kind == "image" {
        let size = match (file.width, file.height) {
            (Some(w), Some(h)) => format!(" {w}x{h}"),
            _ => String::new(),
        };
        let mut row = ViewLine::new(format!("[image] {name}{size}"), Tone::Image);
        row.target = path.clone().map(Target::Image);
        row.link = path;
        out.push(row);
        return;
    }
    let mut row = ViewLine::new(name, Tone::File);
    row.link = path;
    out.push(row);
    if let Some(preview) = file.preview.as_deref().filter(|p| !p.is_empty()) {
        lines_of(preview, Tone::Preview, "  │ ", out);
    }
}

fn result_text(turn: &Turn) -> String {
    let viz_text = turn
        .viz
        .as_ref()
        .and_then(|z| z.get("text"))
        .and_then(|t| t.as_str());
    match (viz_text, turn.result.as_deref()) {
        (Some(t), _) => t.to_string(),
        (None, Some(r)) => r.to_string(),
        (None, None) => turn.reply.clone(),
    }
}

/// One turn, as the page's `renderTurn` lays it out.
///
/// Why: the fold, files and result must read the same in both front ends.
/// What: `open` shows the fold's steps; `assistant` labels the meta line.
/// Test: `the_fixture_turn_renders_folded_then_open` (`tests/tui_contract.rs`),
/// `view::tests::a_streaming_turn_shows_working_and_its_running_step`.
pub fn turn_lines(turn: &Turn, assistant: &str, open: bool) -> Vec<ViewLine> {
    let mut out = Vec::new();
    for att in &turn.attachments {
        let mut row = ViewLine::new(format!("[attachment] {}", clean(&att.name)), Tone::Owner);
        row.right = true;
        out.push(row);
    }
    let start = out.len();
    lines_of(&turn.text, Tone::Owner, "", &mut out);
    out[start..].iter_mut().for_each(|l| l.right = true);
    out.push(ViewLine::new(clean(assistant), Tone::Meta));
    let mut fold = ViewLine::new(fold_label(turn, open), Tone::Fold);
    fold.target = Some(Target::Fold(turn.turn_id.clone()));
    out.push(fold);
    if open {
        step_lines(turn, &mut out);
    }
    for file in &turn.files {
        file_lines(file, &mut out);
    }
    if let Some(title) = turn
        .viz
        .as_ref()
        .and_then(|z| z.get("title"))
        .and_then(|t| t.as_str())
    {
        out.push(ViewLine::new(
            format!("[chart] {}", clean(title)),
            Tone::Meta,
        ));
    }
    let result = result_text(turn);
    if !result.trim().is_empty() {
        lines_of(&result, Tone::Result, "", &mut out);
    }
    if turn.state == "failed" {
        let why = turn.error.as_deref().unwrap_or("backend failure");
        out.push(ViewLine::new(
            format!("failed: {}", clean(why)),
            Tone::Failure,
        ));
    }
    // #12453 I7: a turn stopped by Ctrl-C, or saved `interrupted` by the server.
    match turn.state.as_str() {
        "cancelled" => out.push(ViewLine::new(CANCEL_NOTE, Tone::Failure)),
        "interrupted" => out.push(ViewLine::new(INTERRUPTED_NOTE, Tone::Failure)),
        _ => {}
    }
    out.push(ViewLine::new("", Tone::Result));
    out
}

/// Which way the threads view groups the one list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListTab {
    Projects,
    Threads,
}

/// One row of the threads view.
#[derive(Debug, Clone, PartialEq)]
pub enum ListRow {
    /// A project's heading (Projects view).
    Header(String),
    /// A thread, `depth` levels under its parent (Threads view).
    Thread { depth: usize, thread: ThreadSummary },
}

/// The threads view's rows from the newest-first list.
///
/// Why: the page's two views of one list (#12616).
/// What: Projects groups by project in first-seen order, so the project
/// with the newest thread comes first. Threads lists each thread whose parent
/// is not in the list, with its children nested under it; a cycle stops.
/// Test: `the_fixture_lists_by_project_and_by_parent` (`tests/tui_contract.rs`).
pub fn list_rows(items: &[ThreadSummary], tab: ListTab) -> Vec<ListRow> {
    let mut out = Vec::new();
    match tab {
        ListTab::Projects => {
            let mut projects: Vec<&str> = Vec::new();
            for t in items {
                if !projects.contains(&t.project.as_str()) {
                    projects.push(&t.project);
                }
            }
            for p in projects {
                out.push(ListRow::Header(clean(p)));
                for t in items.iter().filter(|t| t.project == p) {
                    out.push(ListRow::Thread {
                        depth: 0,
                        thread: t.clone(),
                    });
                }
            }
        }
        ListTab::Threads => {
            let known = |id: &str| items.iter().any(|t| t.id == id);
            for t in items
                .iter()
                .filter(|t| t.parent.as_deref().is_none_or(|p| !known(p)))
            {
                nest(items, t, 0, &mut vec![t.id.clone()], &mut out);
            }
        }
    }
    out
}

fn nest(
    items: &[ThreadSummary],
    t: &ThreadSummary,
    depth: usize,
    seen: &mut Vec<String>,
    out: &mut Vec<ListRow>,
) {
    out.push(ListRow::Thread {
        depth,
        thread: t.clone(),
    });
    for child in items
        .iter()
        .filter(|c| c.parent.as_deref() == Some(t.id.as_str()))
    {
        if seen.contains(&child.id) {
            continue;
        }
        seen.push(child.id.clone());
        nest(items, child, depth + 1, seen, out);
    }
}

/// A thread row's second line: assistant · project · when.
pub fn row_sub(t: &ThreadSummary, when: &str) -> String {
    [t.assistant.as_str(), t.project.as_str(), when]
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| clean(s))
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
