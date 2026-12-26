//! The line under an answer to a lookup request that no call served (#13309).
//!
//! Why: asked to open a file in Drive and answer yes or no, an assistant said
//! "yes" with no tool call in the turn. The claim guards read the answer's
//! words, and a bare "yes" holds none they look for.
//! What: [`noted`] reads the owner's request ([`asked`]), not what the answer
//! claims. When a sentence asks to look something up in a named source and no
//! call that reads it ([`sources_of`]) succeeded, the answer stays and gets
//! one line per source: no lookup ran, or none succeeded when a call ran and
//! failed. The line is set before the turn is stored, so replay reads the
//! same text as the owner.
//! Limits: a false line on a correct answer is worse than a missing one, so
//! every doubt gives no line: only the first paragraph is read, only the
//! [`ACTS`] verbs count, and a tool [`super::source_tools`] does not list may
//! have read anything.
//! Test: `super::tests::source_calls_tests` — the whole module.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use super::count_claims::NO_TOOL_RESULT;
use super::live_state::{ToolCallRecord, Turn};
use super::owner_turns::{AskOrigin, owner_question};
use super::source_tools::Source::{self, Calendar, Document, Drive, Mail, Slack};
use super::source_tools::{OUTCOMES, sources_of};
use super::store_claims::NO_SLACK_CALL;
use super::threads::Origin;
use super::writing::{NOT_SEARCHED_NOTE, with_note};
use super::{AskEngine, AskKind};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

/// The verbs that ask for a lookup.
const ACTS: &str = "find|search|open|read|check|look up|list";

/// Words before the request itself.
const FILLER: &str =
    "hi|hey|hello|ok|okay|thanks|yes|no|so|and|then|now|also|please|just|first|next";

/// The start of a sentence that asks for a lookup: the verb itself, or after
/// "can you" (`ability`), "I need you to", "use X to" or "in X,".
static START: LazyLock<Regex> = LazyLock::new(|| {
    regex(&format!(
        r"(?i)^[\s*•\d.)-]*(?:(?:{FILLER})\b[\s,!.-]*)*(?:\w+,\s*)?(?:(?:{FILLER})\b[\s,]*)*(?:(?P<ability>(?:can|could|will|would)\s+you\s+(?:(?:please|also|just|now|first|quickly)\s+)*)|(?:(?:i|we)\s+(?:need|want|would\s+like)|(?:i|we)['’]d\s+like)\s+you\s+to\s+|(?:use|try|call|go\s+to)\s+[^,;:]*?\b(?:to|and)\s+|(?:in|on|from|if)\s+[^;:]*?,\s*(?:please\s+)?)?(?P<verb>{ACTS})(?:[\s:]|$)"
    ))
});

static PARAGRAPH_END: LazyLock<Regex> = LazyLock::new(|| regex(r"\n[^\S\n]*\r?\n"));

/// A sentence end, or a line end.
static SENTENCE_END: LazyLock<Regex> = LazyLock::new(|| regex(r"[.?!]+(?:\s+|$)|\n+"));

/// Text in quotes, read as one word.
static QUOTED: LazyLock<Regex> = LazyLock::new(|| regex(r#"["“][^"”]*["”]|`[^`]*`"#));

/// The request carries its own text, so what follows is not the owner's.
static PASTED: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:this|these|following|quoted)\s+(?:\w+\s+){0,2}?(?:e-?mails?|mails?|slack|documents?|docs?|messages?|texts?|notes?|threads?|drafts?|paragraphs?|sentences?|lists?|logs?|code|files?)\b|\b(?:below|above|pasted|verbatim)\b|\b(?:this|these)\s*:?\s*$",
    )
});

/// A sentence that asks for advice, for work on the text itself, for
/// something new, or for a standing rule.
static OTHER_WORK: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:how (?:to|do|does|can|would|should)|why|differences?|compar\w+|alternatives?|versus|vs|pros|ways? to|find out|open[ -]source|read receipts?|search (?:results?|engines?)|typos?|grammar|spelling|tone|wording|mistakes|an? (?:new|blank)|remind|whenever|every|each|daily|weekly)\b",
    )
});

/// A place that is no document store of the owner's.
static WEB: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)\b(?:web|internet|online|websites?|sites?|urls?|https?|github|repo|code)\b")
});

/// Words of a question about ability in general.
static GENERAL: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\bfrom (?:here|there|(?:my|a|the|this|another) (?:i?phone|ipad|mobile|watch|tablet|mac|laptop|computer|browser|car|app|chat))\b|\b(?:like|such as|ever|in general)\b",
    )
});

/// A quoted text or a file name.
static EXACT: LazyLock<Regex> = LazyLock::new(|| regex(r"\bQUOTED\b|\w\.\w{2,4}\b"));

/// What a phrase is to the verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// What to look up, or where: "search Slack", "check for new mail".
    Object,
    /// Where: "in my Drive".
    Place,
    /// "for the invoice", after the object.
    For,
    Other,
}

/// The words between two prepositions, conjunctions or marks, in lower case.
struct Phrase {
    role: Role,
    /// Whether "and", "or" or a comma joins it to the phrase before.
    joined: bool,
    words: Vec<String>,
}

/// `text` cut into phrases; the first has the role `first`, which is
/// [`Role::Other`] for the text before the verb.
fn phrases(text: &str, first: Role) -> Vec<Phrase> {
    let phrase = |role, joined| Phrase {
        role,
        joined,
        words: Vec::new(),
    };
    let mut out = Vec::new();
    let mut current = phrase(first, false);
    let mut before = String::new();
    for raw in text.split_whitespace() {
        let word = raw
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        let next = match word.as_str() {
            "in" | "on" | "from" | "through" | "within" | "via" | "inside" => {
                Some((Role::Place, false))
            }
            "use" | "try" | "call" if first == Role::Other => Some((Role::Place, false)),
            "to" if before == "go" => Some((Role::Place, false)),
            // "search for X": X is the object.
            "for" if current.role == Role::Object && current.words.is_empty() => {
                before = word;
                continue;
            }
            "for" => Some((Role::For, false)),
            "and" | "or" => Some((current.role, true)),
            "of" | "to" | "about" | "with" | "by" | "at" | "as" | "like" | "between" | "if"
            | "whether" | "that" | "which" | "who" | "when" | "where" | "what" | "named"
            | "called" | "titled" | "than" | "without" | "regarding" | "into" | "using" => {
                Some((Role::Other, false))
            }
            _ => None,
        };
        if let Some((role, joined)) = next {
            out.push(std::mem::replace(&mut current, phrase(role, joined)));
        } else if !word.is_empty() {
            current.words.push(word.clone());
        }
        if raw.ends_with([',', ')']) {
            let role = current.role;
            out.push(std::mem::replace(&mut current, phrase(role, true)));
        } else if raw.ends_with([';', ':']) {
            out.push(std::mem::replace(&mut current, phrase(Role::Other, false)));
        }
        before = word;
    }
    out.push(current);
    out
}

/// The source `words[at]` names, if any.
fn source_at(words: &[String], at: usize) -> Option<Source> {
    let before = at.checked_sub(1).map_or("", |i| words[i].as_str());
    match words[at].as_str() {
        "drive" => {
            let device = ["a", "hard", "flash", "thumb", "usb", "test", "disk"];
            (!device.contains(&before)).then_some(Drive)
        }
        "doc" | "docs" | "sheet" | "sheets" | "slide" | "slides" if before == "google" => {
            Some(Drive)
        }
        "gmail" | "email" | "emails" | "e-mail" | "e-mails" | "mail" | "mails" | "inbox"
        | "inboxes" | "mailbox" | "mailboxes" => Some(Mail),
        "calendar" | "calendars" if before != "a" => Some(Calendar),
        "slack" if before != "a" => Some(Slack),
        "document" | "documents" | "doc" | "docs" => Some(Document),
        _ => None,
    }
}

/// Words after which a phrase is still about the source or item named.
const FOLLOW: &[&str] = &[
    "today",
    "tomorrow",
    "tonight",
    "yesterday",
    "now",
    "again",
    "please",
    "first",
    "too",
    "also",
    "right",
    "next",
    "last",
    "there",
    "quickly",
];

/// The source `phrase` names: as its own noun or as the owner of an item
/// ("Slack messages"), never as a word before another noun ("Slack
/// alternatives", "email address").
fn source_in(phrase: &Phrase) -> Option<Source> {
    const ITEMS: &[&str] = &[
        "file",
        "files",
        "folder",
        "folders",
        "document",
        "documents",
        "doc",
        "docs",
        "sheet",
        "sheets",
        "message",
        "messages",
        "thread",
        "threads",
        "channel",
        "channels",
        "dm",
        "dms",
        "event",
        "events",
        "entry",
        "entries",
        "invite",
        "invites",
        "inbox",
        "account",
        "accounts",
        "attachment",
        "attachments",
        "history",
        "tool",
    ];
    // Words that may stand alone before the source; after "the" or "my" any may.
    const PLAIN: &[&str] = &[
        "a", "an", "all", "any", "some", "new", "newest", "latest", "last", "recent", "unread",
        "google", "shared", "work", "personal",
    ];
    let words = &phrase.words;
    let definite = words.first().is_some_and(|w| is_definite(w));
    (0..words.len()).find_map(|at| {
        let source = source_at(words, at)?;
        let plain = words[..at].iter().all(|w| PLAIN.contains(&w.as_str()));
        if !definite && (!plain || (phrase.joined && at > 0)) {
            return None;
        }
        let mut next = at + 1;
        if words.get(next).is_some_and(|w| ITEMS.contains(&w.as_str())) {
            next += 1;
        }
        words
            .get(next)
            .is_none_or(|w| FOLLOW.contains(&w.as_str()))
            .then_some(source)
    })
}

/// Whether `word` opens a phrase that names one thing.
fn is_definite(word: &str) -> bool {
    ["the", "my", "our"].contains(&word)
}

/// Whether "can you `verb` …" names a definite thing to look up. Anything
/// else asks what the assistant is able to do.
///
/// What: a quoted text, a file name, or "the/my/our" before a singular noun.
/// A whole source ("my inbox") is definite only after "check": "Can you read
/// my mail?" asks about ability.
fn definite(sentence: &str, verb: &str, phrases: &[Phrase]) -> bool {
    if GENERAL.is_match(sentence) {
        return false;
    }
    if EXACT.is_match(sentence) {
        return true;
    }
    phrases
        .iter()
        .filter(|p| matches!(p.role, Role::Object | Role::For))
        .any(|p| {
            let mut words = p.words.as_slice();
            while let Some((last, rest)) = words.split_last()
                && FOLLOW.contains(&last.as_str())
            {
                words = rest;
            }
            let [first, .., head] = words else {
                return false;
            };
            if !is_definite(first) || head.ends_with('s') {
                return false;
            }
            let one = ["last", "latest", "newest", "first", "next"];
            let message = ["email", "e-mail", "mail"].contains(&head.as_str())
                && words.iter().any(|w| one.contains(&w.as_str()));
            let whole = source_at(words, words.len() - 1).is_some_and(|s| s != Document);
            !whole || message || verb == "check"
        })
}

/// The sources `question` asks to look something up in, each once.
///
/// What: the first paragraph, sentence by sentence, up to pasted text. The
/// source must be the verb's object or the place to look.
fn asked(question: &str) -> Vec<Source> {
    let mut out: Vec<Source> = Vec::new();
    let text = owner_question(question).trim_start();
    let first = PARAGRAPH_END.split(text).next().unwrap_or_default();
    for sentence in SENTENCE_END.split(first) {
        if PASTED.is_match(sentence) {
            break;
        }
        for source in asked_in(&QUOTED.replace_all(sentence, " QUOTED ")) {
            if !out.contains(&source) {
                out.push(source);
            }
        }
        // A list or a pasted text follows.
        if sentence.trim_end().ends_with(':') {
            break;
        }
    }
    out
}

/// [`asked`] for one sentence.
fn asked_in(sentence: &str) -> Vec<Source> {
    let Some(start) = START.captures(sentence) else {
        return Vec::new();
    };
    let Some(verb) = start.name("verb") else {
        return Vec::new();
    };
    if OTHER_WORK.is_match(sentence) {
        return Vec::new();
    }
    let after = phrases(&sentence[verb.end()..], Role::Object);
    let act = verb.as_str().to_lowercase();
    if start.name("ability").is_some() && !definite(sentence, &act, &after) {
        return Vec::new();
    }
    let named: Vec<Source> = phrases(&sentence[..verb.start()], Role::Other)
        .iter()
        .chain(&after)
        .filter(|p| matches!(p.role, Role::Object | Role::Place))
        .filter_map(source_in)
        .collect();
    // "The document in Drive" is one lookup, in Drive.
    if named.iter().any(|s| *s != Document) {
        return named.into_iter().filter(|s| *s != Document).collect();
    }
    // "List the documents for a visa" asks for knowledge, not for a lookup.
    if WEB.is_match(sentence) || act == "list" {
        return Vec::new();
    }
    named
}

/// The line for `source` over `calls`; `None` when a call that serves it, or
/// one [`sources_of`] does not know, succeeded.
///
/// What: "ran" would be false after a call that ran and failed, so that turn
/// says that no lookup succeeded.
fn line(source: Source, calls: &[ToolCallRecord]) -> Option<String> {
    let mut outcome = OUTCOMES[0];
    for call in calls {
        if sources_of(&call.name).is_none_or(|sources| sources.contains(&source)) {
            if call.ok {
                return None;
            }
            outcome = OUTCOMES[1];
        }
    }
    Some(source.line(outcome))
}

/// Whether `answer` already accounts for `source`: a claim guard's line says
/// that no call ran, or the engine's own title search, which is no call of
/// the turn, wrote its result.
fn said(answer: &str, source: Source) -> bool {
    // The replies of `writing::settle`, `writing::read_titled` and
    // `source_lookup::settle`.
    const TITLE_SEARCH: [&str; 7] = [
        "Several documents have the title",
        "in my OKG",
        "The document \"",
        "/docs?file=",
        "my knowledge base",
        "my knowledge-base search",
        NOT_SEARCHED_NOTE,
    ];
    answer.contains(NO_TOOL_RESULT)
        || (source == Slack && answer.contains(NO_SLACK_CALL))
        || (source == Document && TITLE_SEARCH.iter().any(|text| answer.contains(text)))
}

/// `answer` without the lines of this module, which the model can copy from
/// an earlier turn; a line left empty goes with its blank line.
fn without_copies(answer: &str) -> Cow<'_, str> {
    let copies: Vec<String> = Source::ALL
        .iter()
        .flat_map(|source| OUTCOMES.map(|outcome| source.line(outcome)))
        .collect();
    if !copies.iter().any(|copy| answer.contains(copy.as_str())) {
        return Cow::Borrowed(answer);
    }
    let mut out: Vec<String> = Vec::new();
    let mut removed = false;
    for line in answer.lines() {
        let mut kept = line.to_string();
        for copy in &copies {
            kept = kept.replace(copy.as_str(), "");
        }
        let blank = kept.trim().is_empty();
        if blank && kept != line {
            removed = true;
            continue;
        }
        if blank && removed && out.last().is_none_or(|last| last.trim().is_empty()) {
            continue;
        }
        removed &= blank;
        out.push(if kept == line {
            kept
        } else {
            kept.trim_end().to_string()
        });
    }
    Cow::Owned(out.join("\n").trim_end().to_string())
}

/// The answer when the model's was only a copied line that is false here.
const NO_ANSWER: &str = "I have no answer to show for this turn.";

/// The start of the owner-request form, which the chat reads only when it
/// ends the reply.
static FORM: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^```ta-request"));

/// `answer` with `note` after its last paragraph, before an owner-request
/// form or a closing thread-name line.
fn placed(answer: &str, note: &str) -> String {
    if answer.trim().is_empty() {
        return note.to_string();
    }
    let Some(form) = FORM.find(answer) else {
        return with_note(answer, note);
    };
    let (text, form) = answer.split_at(form.start());
    match text.trim_end() {
        "" => format!("{note}\n\n{form}"),
        text => format!("{text}\n\n{note}\n\n{form}"),
    }
}

/// `answer`, with one line for each source `question` asks to look something
/// up in that no successful call of `calls` served.
///
/// Why: #13309 — the owner takes "yes" as the outcome of a lookup, and a
/// later turn reads it back as a fact.
/// What: see the module docs. Copied lines go first ([`without_copies`]), so
/// a line stands only when it is true for this turn. With a file sent
/// (`file`), a request for a document may mean that file (#14330), so it gets
/// no line.
/// Test: `super::tests::source_calls_tests::a_source_request_with_no_call_gets_the_line`,
/// `super::tests::source_calls_tests::a_request_that_asks_for_no_lookup_gets_no_line`,
/// `super::tests::source_calls_tests::a_can_you_question_needs_a_definite_thing`,
/// `super::tests::source_calls_tests::only_a_successful_call_to_the_named_source_counts`,
/// `super::tests::source_calls_tests::a_copied_line_is_removed_before_the_decision`,
/// `super::tests::source_calls_tests::the_line_goes_before_an_owner_request_form`,
/// `super::tests::source_calls_tests::an_answer_that_says_so_gets_no_second_line`.
pub(super) fn noted<'a>(
    answer: &'a str,
    question: &str,
    calls: &[ToolCallRecord],
    file: bool,
) -> Cow<'a, str> {
    let text = without_copies(answer);
    let lines: Vec<String> = asked(question)
        .into_iter()
        .filter(|source| !(file && *source == Document) && !said(&text, *source))
        .filter_map(|source| line(source, calls))
        .collect();
    if !lines.is_empty() {
        tracing::warn!("ask: a lookup request had no successful call; line added");
        return Cow::Owned(placed(&text, &lines.join(" ")));
    }
    if text.trim().is_empty() && !answer.trim().is_empty() {
        return Cow::Borrowed(NO_ANSWER);
    }
    text
}

impl AskEngine {
    /// [`noted`] over this engine's settled `answer`.
    ///
    /// Why: #13309 — an event's or a finished handoff's text is data, not a
    /// request, and a brief's or a digest's reader parses the reply.
    /// What: those answers are returned as they are.
    /// Test: `super::tests::source_calls_tests::event_text_is_no_request`,
    /// `super::tests::source_calls_tests::a_thread_ask_stores_the_line`,
    /// `super::tests::source_calls_tests::an_unbacked_yes_is_returned_logged_and_replayed_with_the_line`.
    pub(super) fn source_noted(&self, answer: String, question: &str, turn: &Turn) -> String {
        let data = matches!(
            self.origin,
            Some(AskOrigin::Event | AskOrigin::HandoffFinished)
        ) || self
            .thread
            .as_ref()
            .is_some_and(|t| t.origin == Origin::Event);
        if data || self.kind != AskKind::Ask {
            return answer;
        }
        noted(&answer, question, &turn.calls, turn.file.is_some()).into_owned()
    }
}
