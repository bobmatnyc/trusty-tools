//! The writing flow's engine steps: a document asked for by title, and the
//! answer settled against what the turn found (#12832).
//!
//! Why: in the writing acceptance run a model asked to open a manuscript by its title
//! proposed a handoff and never searched, and a reply may name a path no
//! search returned. A prompt does not make a local model comply.
//! What:
//! - [`read_titled`]: when the question holds a document title of two or
//!   more words ([`okg_docs::named_title`]), the engine runs `okg_search`
//!   for that title before the model, through the logged registry, and puts
//!   the call and its result in the transcript after the question.
//!   A by-title lookup request ([`lookup_title`], #12832 item 11) is read
//!   only for the document with exactly that title. #14319: when several
//!   documents have the title, someone can answer, and the request is a
//!   lookup, build or revise request, no search runs and the ask ends with
//!   [`tie_list`] and a question before the model. Any other request runs.
//!   #13620: the documents are those a search of the assistant's own index
//!   returns for the question (or the asked title), one head read each;
//!   no folder is walked. A refused search skips the title steps.
//! - [`settle`]: an editor link the model put under a host
//!   (`http://localhost:8080/docs?file=…`) loses the host, so only the
//!   relative `/docs?file=…` link shows. A question naming a title gets that
//!   document's source file and editor link appended when the answer lacks
//!   them; the link is never added twice. A by-title lookup request
//!   ([`lookup_title`]; a build or revise request is none) whose title no
//!   document has gets `titled_reply` in place of the answer, unless this
//!   turn read a saved file of that title (#13415: `read_saved_file`); one whose
//!   document the answer names by neither source path nor editor link gets
//!   it too; any other keeps the answer, with what it lacks appended as
//!   above. #14319: with several documents of that title the answer gets
//!   [`tie_list`] instead of one document's path. When no
//!   `okg_search` of the turn found a file holding every term (each found
//!   nothing, or only retried with fewer terms), an answer naming a `.md`,
//!   `.markdown` or `.txt` path that no successful tool result, refused
//!   duplicate save (#12831) or the
//!   question holds as a whole path, and that does not exist (#12869:
//!   `unmatched_path`), is replaced by [`no_match_reply`]. Then
//!   [`handoff_claims::guard`] runs. #13620: when the search was refused,
//!   the title steps are skipped and a turn that needed documents (a by-title
//!   lookup, an `okg_search` call, or an answer naming a text file) gets one
//!   [`NOT_SEARCHED_NOTE`].
//!   Any other answer is returned byte for byte.
//!
//! Test: `super::tests::writing_tests`.

use std::path::{Component, Path};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::json;
use trusty_code::agent_loop::Transcript;
use trusty_code::llm::{FunctionCall, ToolCall};
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::handoff_claims;
use super::live_state::ToolCallRecord;
use super::okg_docs::{self, Document};
use super::okg_index::{OkgIndex, Refused};
use super::okg_search::{CLOSEST_TITLES, FEWER_TERMS, NO_MATCHES, OKG_SEARCH_TOOL_NAME};
use super::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME;
use super::save_markdown::SAVE_MARKDOWN_TOOL_NAME;
use super::save_markdown::gated::already_saved;
use super::source_lookup;
use super::turn_scope::Reader;
use crate::assistants::AssistantHome;

/// #13620: the one note a turn gets when its documents could not be searched.
pub const NOT_SEARCHED_NOTE: &str =
    "Note: documents could not be searched, so no document title was checked.";

/// The tool call id the title read carries in the transcript.
const TITLE_READ_CALL_ID: &str = "engine-read-title";

/// A line the chat window takes as a thread name (#12617): `thread_names.py`
/// `_LINE_RE`, any case, after optional whitespace and `-`/`+`/`>` markers.
/// Group 1 is the raw name (#13197).
static THREAD_NAME_LINE: LazyLock<Regex> = LazyLock::new(|| {
    // #13197: the whole `_LINE_RE`, so the name value can be read too.
    Regex::new(concat!(
        r"(?i)^\s*(?:[-+]\s+|>\s*)*[*_`]{0,3}thread-name",
        r"[*_`]{0,3}:[*_`]{0,3}\s*(.*?)\s*$"
    ))
    .expect("static regex")
});

/// The longest name a thread header shows, in characters (`thread_names.py`
/// `MAX_NAME`).
pub(crate) const MAX_NAME: usize = 80;

/// A name the thread header can show, or `None` when `raw` is empty.
///
/// Why: #13197 — the Rust rule must give the name the shared cases
/// (`tests/fixtures/name_lines.json`) give, as `thread_names.clean_name` does.
/// What: whitespace runs become one space; wrapping `"'`*_` marks, outer
/// whitespace and trailing dots go; a name over [`MAX_NAME`] characters is
/// cut to `MAX_NAME - 1` and ends in `…`.
/// Test: `super::tests::name_line_tests::the_rust_rule_matches_every_shared_case`.
pub(crate) fn clean_name(raw: &str) -> Option<String> {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = joined
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '_'))
        .trim()
        .trim_end_matches('.');
    if name.is_empty() {
        return None;
    }
    if name.chars().count() <= MAX_NAME {
        return Some(name.to_string());
    }
    let cut: String = name.chars().take(MAX_NAME - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// Whether `line` is a line the chat window reads as a thread name.
/// Test: `super::tests::mail_tests::a_thread_name_line_is_refused`.
pub(crate) fn is_name_line(line: &str) -> bool {
    THREAD_NAME_LINE.is_match(line)
}

/// A file path ending in a text extension.
static PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z0-9_~./-]*[A-Za-z0-9_-]\.(?:md|markdown|txt)\b").expect("static regex")
});

/// #12832: an editor link under a host: `<scheme>://<host>` right before
/// `/docs?file=`. Group 1 is the relative link's start.
static HOSTED_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s/?#<>()\[\]`'"]+(/docs\?file=)"#)
        .expect("static regex")
});

/// The documents a search of `home`'s own index returns for the title `asked`,
/// else for `question`.
///
/// Why: #13620 — a walk over every OKG file's head cost 27-111 s per ask.
/// What: [`OkgIndex::documents_for`]: the bound index only, one head read
/// per hit file, never a walk; a refusal is returned, never read as "no
/// documents". #14319: a title that can end earlier ([`okg_docs::cut_title`])
/// is searched for in that form too, so extra words push no document out.
/// Test: `super::tests::okg_index_tests::an_ordinary_ask_and_a_title_ask_walk_nothing`,
/// `super::tests::writing_tests::words_after_a_title_do_not_crowd_it_out_of_the_search`.
async fn documents(
    home: &AssistantHome,
    asked: Option<&str>,
    question: &str,
) -> Result<Vec<Document>, Refused> {
    let index = OkgIndex::for_home(home);
    let query = asked.unwrap_or(question);
    let mut docs = index.documents_for(query).await?;
    if let Some(cut) = asked.and(okg_docs::cut_title(question))
        && okg_docs::normalize(cut) != okg_docs::normalize(query)
    {
        docs.extend(index.documents_for(cut).await?);
    }
    Ok(docs)
}

/// The document a title in `question` names.
struct Named<'a> {
    doc: &'a Document,
    title: &'a str,
    /// Every document it can be, `doc` first (#14319: more than one is a tie).
    all: Vec<&'a Document>,
}

/// The document `question` names by title: the one titled `asked` on a
/// by-title lookup, else the longest title the question holds.
fn named<'a>(asked: Option<&str>, question: &str, docs: &'a [Document]) -> Option<Named<'a>> {
    let (_, title) = match asked {
        Some(asked) => okg_docs::asked_title(asked, question, docs),
        None => okg_docs::named_title(question, docs),
    }?;
    let all = okg_docs::same_title(title, question, docs);
    let doc = *all.first()?;
    Some(Named { doc, title, all })
}

/// The heading and list that name each document titled `title` (#14319).
///
/// What: the owner gets full paths; any other reader gets the path under the
/// OKG, which [`okg_docs::same_title`] takes as an answer too.
/// Test: `super::tests::writing_tests::only_the_owner_gets_full_paths_in_a_tie`.
fn tie_list(title: &str, all: &[&Document], owner: bool) -> String {
    let mut out = format!("Several documents have the title \"{title}\":");
    for doc in all {
        let path = match owner {
            true => doc.source.display().to_string(),
            false => doc.rel.clone(),
        };
        out.push_str(&format!("\n- `{path}`"));
    }
    out
}

/// What [`read_titled`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleRead {
    /// No document was named, or the documents could not be searched.
    None,
    /// This title was searched for, whether or not the search succeeded
    /// (#12841: the source lookup classifies a failed title read too).
    Searched(String),
    /// #14319: several documents have the title; the question to answer with.
    Tied(String),
}

/// The engine's own title search, before the model runs.
///
/// What: see the module docs. A search that fails or passes `bound` is
/// logged and leaves the transcript alone; the model then runs as before and
/// [`settle`] still names the document. When `reader` cannot
/// answer, on a request that is no lookup ([`lookup_title`],
/// [`okg_docs::opens_title`]), build or revise request
/// ([`source_lookup::builds_title`]), and on one that starts with the "none of
/// these" the question offers, a tie is searched by its title and [`settle`]
/// names every match.
/// Test: `super::tests::writing_tests::a_title_question_is_answered_with_the_source_path`,
/// `super::tests::writing_tests::a_failed_title_read_still_names_the_source`,
/// `super::tests::writing_tests::a_title_tie_asks_which_document_and_opens_none`,
/// `super::tests::writing_tests::a_scheduled_turn_names_every_tied_document`,
/// `super::tests::writing_tests::another_request_holding_a_tied_title_runs`,
/// `super::tests::writing_tests::none_of_these_is_not_asked_again`,
/// `super::tests::writing_tests::a_tied_title_with_a_mark_inside_asks_which`,
/// `super::tests::source_lookup_tests::a_failed_read_of_an_unparsed_title_gives_the_not_found_reply`.
pub async fn read_titled(
    question: &str,
    home: &AssistantHome,
    registry: &ToolRegistry,
    transcript: &mut Transcript,
    bound: Duration,
    reader: Reader,
) -> TitleRead {
    // #12832 item 11: a by-title lookup is read by its whole title.
    let asked = lookup_title(question);
    // #13620: a refused search skips the title read; `settle` adds the note.
    let docs = match documents(home, asked.as_deref(), question).await {
        Ok(docs) => docs,
        Err(e) => {
            tracing::warn!(error = %e, "ask: title read skipped");
            return TitleRead::None;
        }
    };
    let Some(Named { title, all, .. }) = named(asked.as_deref(), question, &docs) else {
        return TitleRead::None;
    };
    // #14319: a title in any other request never stops it.
    let start = question.trim_start().to_lowercase();
    let wanted = !start.starts_with("none of these")
        && (asked.is_some()
            || all.iter().flat_map(|doc| &doc.titles).any(|written| {
                // One spelling can hold a mark another lacks (`dr-smith-notes`).
                okg_docs::normalize(written) == okg_docs::normalize(title)
                    && (source_lookup::builds_title(question, written)
                        || okg_docs::opens_title(question, written))
            }));
    if reader.can_answer && wanted && all.len() > 1 {
        tracing::info!(
            matches = all.len(),
            "ask: several documents have the title; asked which"
        );
        return TitleRead::Tied(format!(
            "{}\n\nWhich one do you mean? Answer with its path, or say none of these.",
            tie_list(title, &all, reader.owner)
        ));
    }
    let args = json!({ "query": title });
    let dispatch = registry.dispatch(OKG_SEARCH_TOOL_NAME, args.clone());
    let result = match tokio::time::timeout(bound, dispatch).await {
        Ok(ToolResult::Success { text, .. }) => text,
        Ok(other) => {
            tracing::warn!(error = %other.content(), "ask: title read failed; the model runs without it");
            // #12841: the title is returned so the failure is classified.
            return TitleRead::Searched(title.to_string());
        }
        Err(_) => {
            tracing::warn!("ask: title read timed out; the model runs without it");
            return TitleRead::Searched(title.to_string());
        }
    };
    tracing::info!("ask: engine read tool={OKG_SEARCH_TOOL_NAME} result=ok (title)");
    let call = ToolCall {
        id: TITLE_READ_CALL_ID.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: OKG_SEARCH_TOOL_NAME.into(),
            arguments: args.to_string(),
        },
    };
    transcript.push_assistant(None, std::slice::from_ref(&call));
    transcript.push_tool_result(TITLE_READ_CALL_ID, OKG_SEARCH_TOOL_NAME, &result);
    TitleRead::Searched(title.to_string())
}

/// `answer`'s closing thread-name line, if any: the body before it, less
/// trailing blank lines, and the raw line.
///
/// Why: #13237 — the chat client takes the last non-blank line as the thread
/// name, so a settle-time line must go before it, never after.
/// What: the last non-blank line is the name line when [`is_name_line`]
/// matches it and no code fence is open above it (`thread_names.split_name`'s
/// fence rule); an empty `thread-name:` line counts. `None` otherwise.
/// Test: `super::tests::name_line_tests::the_rust_rule_matches_every_shared_case`,
/// `super::tests::store_claims_tests::a_name_like_line_that_is_not_the_closing_line_is_not_the_name`.
pub(crate) fn split_name_line(answer: &str) -> Option<(&str, &str)> {
    let mut fence = false;
    let mut last: Option<(usize, &str)> = None;
    let mut start = 0;
    for line in answer.split('\n') {
        if !line.trim().is_empty() {
            last = (!fence).then_some((start, line));
        }
        // #13237: a name-like line inside an open fence is fence text, no name.
        if line.trim_start().starts_with("```") {
            fence = !fence;
        }
        start += line.len() + 1;
    }
    let (at, line) = last.filter(|(_, l)| is_name_line(l))?;
    // #13197: the lines above the name line, less trailing blank lines; the
    // text itself is kept as is.
    let mut body = answer[..at].strip_suffix('\n').unwrap_or("");
    loop {
        let line_start = body.rfind('\n').map_or(0, |j| j + 1);
        if !body[line_start..].trim().is_empty() {
            break;
        }
        if line_start == 0 {
            body = "";
            break;
        }
        body = &body[..line_start - 1];
    }
    Some((body, line.trim_end()))
}

/// `answer` without its closing thread-name line, and the cleaned name.
///
/// Why: #13197 — the Rust rule must match the shared name-line cases
/// (`tests/fixtures/name_lines.json`) that `thread_names.split_name` meets.
/// What: with a closing name line ([`split_name_line`]) the body and the
/// line's [`clean_name`]d value (`None` for an empty name); with none,
/// `answer` byte for byte and `None`.
/// Test: `super::tests::name_line_tests::the_rust_rule_matches_every_shared_case`,
/// `super::tests::store_claims_tests::the_not_saved_line_goes_before_a_closing_thread_name_line`.
pub(crate) fn split_name(answer: &str) -> (&str, Option<String>) {
    match split_name_line(answer) {
        Some((body, line)) => (body, name_of(line)),
        // #13197: no name line, so the answer comes back unchanged.
        None => (answer, None),
    }
}

/// The cleaned name a thread-name `line` carries; `None` when `line` is not
/// one or its name is empty.
fn name_of(line: &str) -> Option<String> {
    let raw = THREAD_NAME_LINE.captures(line)?.get(1)?.as_str();
    clean_name(raw)
}

/// Add `note` as a paragraph, before a closing `thread-name:` line if any
/// ([`split_name_line`]).
/// Test: `super::tests::writing_unit_tests::a_note_goes_before_the_thread_name_line`,
/// `super::tests::writing_unit_tests::a_note_goes_before_a_marked_thread_name_line`.
pub fn append_note(answer: &mut String, note: &str) {
    // #13237: every settle-time line keeps the name line last.
    // #13197: the raw line is put back, so its marks survive.
    *answer = match split_name_line(answer) {
        Some((body, line)) if body.trim().is_empty() => format!("{note}\n\n{line}"),
        Some((body, line)) => format!("{}\n\n{note}\n\n{line}", body.trim_end()),
        None => format!("{}\n\n{note}", answer.trim_end()),
    };
}

/// `answer` with `note` added by [`append_note`].
/// Test: `super::tests::store_claims_tests::both_asks_keep_the_thread_name_line_last`.
pub(crate) fn with_note(answer: &str, note: &str) -> String {
    let mut out = answer.to_string();
    append_note(&mut out, note);
    out
}

/// The reply that replaces an answer naming a path after a turn whose
/// searches matched no file: no path, and the closest titles they named.
/// Test: `super::tests::writing_tests::a_no_match_answer_never_invents_a_path`.
pub fn no_match_reply(closest: Option<&str>) -> String {
    let mut reply =
        "No document in my OKG matched that, so I am not giving a path for it.".to_string();
    match closest {
        Some(line) => reply.push_str(&format!(
            " The closest document titles are: {}.",
            line.trim_start_matches(CLOSEST_TITLES).trim()
        )),
        None => reply.push_str(" No document title is close to it."),
    }
    reply
}

/// Whether `text` holds `path`'s display form.
fn names(text: &str, path: &Path) -> bool {
    text.contains(&path.display().to_string())
}

/// Whether `text` holds the same-origin `link` on its own, not as the tail
/// of a longer path.
/// Test: `super::tests::writing_tests::a_link_under_an_invented_host_gets_the_real_one`.
fn has_link(text: &str, link: &str) -> bool {
    text.match_indices(link).any(|(i, _)| {
        !text[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || "/:.-_".contains(c))
    })
}

/// The answer the ask returns, settled against what the turn found.
///
/// Why: #12832 criteria 1, 3, 4 and 6 — the source path of a manuscript
/// asked for by title, its editor link, no invented path after no match,
/// and no "handed off" without a done record.
/// What: see the module docs; `calls` are this turn's tool calls, `owner` is
/// [`Reader::owner`].
/// Test: `super::tests::writing_tests` — the whole module.
pub async fn settle(
    answer: &str,
    question: &str,
    calls: &[ToolCallRecord],
    home: &AssistantHome,
    owner: bool,
) -> String {
    let mut out = relative_links(answer);
    // #12832 item 11: only a lookup by title may replace the answer.
    let asked = lookup_title(question);
    let docs = match documents(home, asked.as_deref(), question).await {
        Ok(docs) => docs,
        Err(e) => return unsearched(out, &e, asked.is_some(), question, calls, home),
    };
    let named = named(asked.as_deref(), question, &docs);
    match (asked.as_deref(), named) {
        // #14319: never one of several; the ask may already have ended with it.
        (_, Some(Named { title, all, .. })) if all.len() > 1 => {
            let list = tie_list(title, &all, owner);
            if !out.contains(&list) {
                append_note(&mut out, &list);
            }
        }
        // #13415: a saved file is outside the OKG; its answer stays.
        // #14319: the file can hold the title as cut at its first mark too.
        (Some(asked), None)
            if read_saved_file(asked, calls)
                || okg_docs::cut_title(question).is_some_and(|cut| read_saved_file(cut, calls)) => {
        }
        (Some(asked), None) => out = titled_reply(asked, None, &docs, &out),
        (Some(asked), Some(Named { doc, title, .. }))
            if !names(&out, &doc.source)
                && !has_link(&out, &okg_docs::editor_link(&doc.source)) =>
        {
            out = titled_reply(asked, Some((doc, title)), &docs, &out);
        }
        (_, Some(Named { doc, title, .. })) => {
            let link = okg_docs::editor_link(&doc.source);
            let linked = has_link(&out, &link);
            if !names(&out, &doc.source) {
                let mut note =
                    format!("The document \"{title}\" is at `{}`.", doc.source.display());
                if !linked {
                    note.push_str(&format!(" Open it in the editor: {link}"));
                }
                append_note(&mut out, &note);
            } else if !linked {
                append_note(&mut out, &format!("Open it in the editor: {link}"));
            }
        }
        (None, None) => {
            if let Some(reply) = unmatched_path(&out, question, calls, home) {
                out = reply;
            }
        }
    }
    handoff_claims::guard(&out, calls, home)
}

/// Whether this turn read a saved file titled `asked`.
///
/// Why: #13415 — a file `save_markdown` kept is not in the OKG, and a correct
/// answer from it became "not found". The title must fit: the engine itself
/// reads an article the author edited (`read_saved::reread_edited_article`),
/// and that read must not let an invented draft of another title stand.
/// What: a successful `read_saved_markdown` result starting `` Saved file ` ``
/// (its list of names and its errors start otherwise) whose file name or
/// first `# ` heading holds the words of `asked` in a row.
/// Test: `super::tests::okg_index_tests::an_answer_from_a_saved_file_read_this_turn_is_kept`,
/// `super::tests::okg_index_tests::a_failed_or_other_saved_file_read_keeps_no_answer`.
fn read_saved_file(asked: &str, calls: &[ToolCallRecord]) -> bool {
    let words = |s: &str| format!(" {} ", okg_docs::normalize(s));
    let want = words(asked);
    calls
        .iter()
        .filter(|c| c.ok && c.name == READ_SAVED_MARKDOWN_TOOL_NAME)
        .filter_map(|c| c.text.strip_prefix("Saved file `"))
        .any(|read| {
            let name = read.split('`').next();
            let heading = read.lines().find_map(|l| l.strip_prefix("# "));
            name.into_iter()
                .chain(heading)
                .any(|title| words(title).contains(&want))
        })
}

/// [`settle`] after a refused search: no title step runs.
///
/// Why: #13620 step 6 — with the index unreachable or not ready, the ask
/// still answers, never walks a folder, and says once that documents could
/// not be searched.
/// What: [`unmatched_path`] (it reads only this turn's tool results), then
/// [`NOT_SEARCHED_NOTE`] when the turn needed documents: a by-title lookup
/// (`asked`), an `okg_search` call, or an answer naming a text file; then
/// [`handoff_claims::guard`]. #13766: a refusal written for the owner (an
/// empty index) is the note itself, unless the answer already holds its text.
/// Test: `super::tests::okg_index_tests::an_unreachable_daemon_is_refused_with_no_walk`,
/// `super::tests::okg_index_tests::the_reply_tells_the_owner_the_index_is_empty_once`.
fn unsearched(
    mut out: String,
    refused: &Refused,
    asked: bool,
    question: &str,
    calls: &[ToolCallRecord],
    home: &AssistantHome,
) -> String {
    tracing::warn!(error = %refused, "ask: title checks skipped");
    if let Some(reply) = unmatched_path(&out, question, calls, home) {
        out = reply;
    }
    let searched = calls.iter().any(|c| c.name == OKG_SEARCH_TOOL_NAME);
    if asked || searched || PATH.is_match(&out) {
        if !refused.for_owner {
            append_note(&mut out, NOT_SEARCHED_NOTE);
        } else if !out.contains(&refused.reason) {
            append_note(&mut out, &format!("Note: {refused}."));
        }
    }
    handoff_claims::guard(&out, calls, home)
}

/// The title of a by-title lookup request, or `None`.
///
/// Why: #12832 item 11 (Architect ruling) — the by-title reply answers a
/// lookup only; a build or revise request ("Revise my draft titled …") keeps
/// the model's answer and is read as on main, by [`okg_docs::named_title`].
/// What: [`okg_docs::requested_title`], unless
/// [`source_lookup::builds_or_revises`]; [`read_titled`] and [`settle`] both
/// decide by this one function.
/// Test: `super::tests::writing_tests::a_revise_request_by_title_keeps_the_model_revision`,
/// `super::tests::writing_tests::a_rewrite_request_for_a_missing_title_keeps_the_model_text`,
/// `super::tests::writing_tests::a_by_title_request_returns_the_editor_link`.
fn lookup_title(question: &str) -> Option<String> {
    if source_lookup::builds_or_revises(question) {
        return None;
    }
    okg_docs::requested_title(question)
}

/// The reply to a by-title lookup request for `asked` ([`lookup_title`]),
/// in place of the model's answer.
///
/// Why: #12832 item 11 — the model's generic no-access reply never stands
/// for a lookup naming a draft by title.
/// What: [`settle`] calls it when no document has the title `asked` and no
/// saved file of that title was read this turn ([`read_saved_file`]), or
/// when the answer names the document by neither source path nor editor
/// link. The document `found` under that title gets its
/// source file and editor link; else the title was not found, with up to
/// three closest titles ([`okg_docs::closest_titles`]) and no path or link.
/// A closing `thread-name:` line of `answer` is kept.
/// Test: `super::tests::writing_tests::a_by_title_request_returns_the_editor_link`,
/// `super::tests::writing_tests::a_titled_request_for_a_missing_title_says_not_found`,
/// `super::tests::writing_tests::a_one_word_title_is_looked_up_only_on_the_by_title_form`,
/// `super::tests::writing_tests::a_found_title_keeps_an_answer_that_holds_the_link`.
fn titled_reply(
    asked: &str,
    found: Option<(&Document, &str)>,
    docs: &[Document],
    answer: &str,
) -> String {
    let mut reply = match found {
        Some((doc, title)) => format!(
            "The document \"{title}\" is at `{}`. Open it in the editor: {}",
            doc.source.display(),
            okg_docs::editor_link(&doc.source)
        ),
        None => {
            tracing::warn!("ask: no document has the requested title; answer replaced");
            let closest: Vec<String> = okg_docs::closest_titles(asked, docs)
                .iter()
                .map(|t| format!("\"{t}\""))
                .collect();
            let mut reply = format!(
                "The title \"{asked}\" was not found in my OKG, so I have no editor link for it."
            );
            if closest.is_empty() {
                reply.push_str(" No document title is close to it.");
            } else {
                reply.push_str(&format!(
                    " The closest document titles are: {}.",
                    closest.join(", ")
                ));
            }
            reply
        }
    };
    for line in answer.lines().filter(|l| is_name_line(l)) {
        reply.push_str(&format!("\n\n{line}"));
    }
    reply
}

/// `answer` with every editor link under a host made relative: only the
/// same-origin `/docs?file=…` link may show (#12832, Architect ruling).
/// Test: `super::tests::writing_tests::a_link_under_an_invented_host_gets_the_real_one`.
fn relative_links(answer: &str) -> String {
    let out = HOSTED_LINK.replace_all(answer, "$1");
    if out != answer {
        tracing::info!("ask: an editor link under a host was made relative");
    }
    out.into_owned()
}

/// Whether `path` names a file or folder: absolute, or relative to `okg`
/// with plain components only.
fn exists(okg: &Path, path: &str) -> bool {
    let path = Path::new(path);
    if path.is_absolute() {
        return path.exists();
    }
    path.components().all(|c| matches!(c, Component::Normal(_))) && okg.join(path).exists()
}

/// The [`no_match_reply`] for `answer` when no search of the turn matched a
/// file and `answer` names a path that is not legitimate; `None` otherwise.
/// #12869: a path is legitimate when `question` or a successful tool result
/// holds it as a whole path token (a bare file name may end one), when a
/// refused duplicate save names it ([`already_saved`]), when it
/// exists under the OKG or as an absolute path, or when it is this
/// instance's `okg://` path to an OKG file. A closing `thread-name:` line is
/// kept. #12831 has already marked such a path as from the conversation;
/// this reply also says no document matched and names the closest titles.
/// Test: `super::tests::catch_up_retrieval_tests::an_answer_naming_a_fewer_terms_result_path_is_kept`,
/// `super::tests::approved_save_tests::a_refused_duplicate_save_cites_the_existing_file_without_a_no_file_note`,
/// `super::tests::catch_up_retrieval_tests::an_answer_naming_a_listed_source_after_no_match_is_kept`,
/// `super::tests::catch_up_retrieval_tests::an_invented_path_after_a_partial_search_is_still_replaced`.
fn unmatched_path(
    answer: &str,
    question: &str,
    calls: &[ToolCallRecord],
    home: &AssistantHome,
) -> Option<String> {
    let searches: Vec<&ToolCallRecord> = calls
        .iter()
        .filter(|c| c.name == OKG_SEARCH_TOOL_NAME)
        .collect();
    let unmatched = |c: &&ToolCallRecord| {
        c.ok && (c.text.starts_with(NO_MATCHES) || c.text.starts_with(FEWER_TERMS))
    };
    if searches.is_empty() || !searches.iter().all(unmatched) {
        return None;
    }
    // #12869: whole path tokens of what this ask read, never a substring of
    // it, and never a failed call's text (it can echo a path it never read).
    let read = std::iter::once(question).chain(calls.iter().filter(|c| c.ok).map(|c| &c.text[..]));
    // #12831: a refused duplicate save names a file that is on disk.
    let refused = calls
        .iter()
        .filter(|c| c.name == SAVE_MARKDOWN_TOOL_NAME)
        .filter_map(|c| already_saved(&c.text));
    let read = read.chain(refused);
    let returned: Vec<String> = read
        .flat_map(|text| PATH.find_iter(text))
        .map(|m| m.as_str().to_lowercase())
        .collect();
    let okg = home.okg_dir();
    // `okg://<id>/<rel>`: PATH starts after the `okg:` scheme.
    let own = format!("//{}/", home.id().as_str());
    let legitimate = |m: &regex::Match| {
        let path = m.as_str();
        let lower = path.to_lowercase();
        let name = (!path.contains('/')).then(|| format!("/{lower}"));
        returned
            .iter()
            .any(|r| *r == lower || name.as_ref().is_some_and(|n| r.ends_with(n)))
            || exists(&okg, path)
            || (answer[..m.start()].ends_with("okg:")
                && path.strip_prefix(&own).is_some_and(|rel| exists(&okg, rel)))
    };
    let invented = PATH.find_iter(answer).find(|m| !legitimate(m))?;
    tracing::warn!(
        path = invented.as_str(),
        "ask: the answer named a path after searches that matched no file; replaced"
    );
    let closest = searches
        .iter()
        .flat_map(|c| c.text.lines())
        .find(|l| l.starts_with(CLOSEST_TITLES));
    let mut reply = no_match_reply(closest);
    for line in answer.lines().filter(|l| is_name_line(l)) {
        reply.push_str(&format!("\n\n{line}"));
    }
    Some(reply)
}
