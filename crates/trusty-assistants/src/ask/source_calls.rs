//! The line under a claimed lookup that no call served (#13309).
//!
//! Why: asked to open a file in Drive and answer yes or no, an assistant said
//! "yes" with no tool call in the turn. The claim guards read the answer's
//! words, and a bare "yes" holds none they look for.
//! What: [`noted`] adds one line per source when the owner's request asks to
//! look something up in it ([`asked`]), no call of the turn reads it
//! ([`sources_of`]), and the answer claims that it was done
//! ([`claims_success`]). Every other answer stays as it is. The line is set
//! before the turn is stored, so replay reads the same text as the owner.
//! Limits: a false line on a correct answer is worse than a missing one, so
//! every doubt gives no line. Not covered: a claim in other words, and a
//! claim after a call that failed.
//! Test: `super::tests::source_calls_tests` — the whole module.

use std::sync::LazyLock;

use regex::Regex;

use super::live_state::{ToolCallRecord, Turn};
use super::owner_turns::{AskOrigin, owner_question};
use super::source_tools::Source::{self, Calendar, Document, Drive, Mail, Slack};
use super::source_tools::sources_of;
use super::threads::Origin;
use super::writing::with_note;
use super::{AskEngine, AskKind};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

/// The verbs that ask for a lookup.
const ACTS: &str = "find|search|open|read|check|look up";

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
        r"(?i)\b(?:this|these|following|quoted)\s+(?:\w+\s+){0,2}?(?:e-?mails?|mails?|slack|documents?|docs?|messages?|texts?|notes?|threads?|drafts?|paragraphs?|sentences?|lists?|logs?|code|files?)\b|\b(?:below|above|pasted|verbatim)\b|\b(?:this|these)\s*$",
    )
});

/// A sentence that asks for advice, for work on the text itself, for
/// something new, or for a standing rule.
static OTHER_WORK: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:how (?:to|do|does|can|would|should)|why|differences?|compar\w+|alternatives?|versus|vs|pros|ways? to|find out|open[ -]source|read receipts?|search (?:results?|engines?)|typos?|grammar|spelling|tone|wording|mistakes|an? (?:new|blank)|remind|from now on|whenever|every|each|daily|weekly)\b",
    )
});

/// A place that is no document store of the owner's, or what the assistant
/// knows.
static ELSEWHERE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:web|internet|online|websites?|sites?|urls?|https?|github|repo|code|knowledge|know)\b",
    )
});

/// The words between two prepositions, conjunctions or marks, in lower case.
struct Phrase {
    /// Whether it names what to look up, or where: "search Slack", "in my
    /// Drive".
    read: bool,
    /// Whether "and", "or" or a comma joins it to the phrase before.
    joined: bool,
    words: Vec<String>,
}

/// `text`, before or after the verb, cut into phrases. The verb's object
/// comes first after it.
fn phrases(text: &str, after_verb: bool) -> Vec<Phrase> {
    let phrase = |read, joined| Phrase {
        read,
        joined,
        words: Vec::new(),
    };
    let mut out = Vec::new();
    let mut current = phrase(after_verb, false);
    let mut before = String::new();
    for raw in text.split_whitespace() {
        let word = raw
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        if raw.starts_with('(') {
            out.push(std::mem::replace(&mut current, phrase(false, false)));
        }
        let next = match word.as_str() {
            "in" | "on" | "from" | "through" | "within" | "via" | "inside" => Some((true, false)),
            "use" | "try" | "call" if !after_verb => Some((true, false)),
            "to" if before == "go" => Some((true, false)),
            // "search for X": X is the object.
            "for" if current.read && current.words.is_empty() => {
                before = word;
                continue;
            }
            "and" | "or" => Some((current.read, true)),
            "for" | "of" | "to" | "about" | "with" | "by" | "at" | "as" | "like" | "between"
            | "if" | "whether" | "that" | "which" | "who" | "when" | "where" | "what" | "named"
            | "called" | "titled" | "than" | "without" | "regarding" | "into" | "using" => {
                Some((false, false))
            }
            _ => None,
        };
        if let Some((read, joined)) = next {
            out.push(std::mem::replace(&mut current, phrase(read, joined)));
        } else if !word.is_empty() {
            current.words.push(word.clone());
        }
        if raw.ends_with([',', ')']) {
            let read = current.read;
            out.push(std::mem::replace(&mut current, phrase(read, true)));
        } else if raw.ends_with([';', ':']) {
            out.push(std::mem::replace(&mut current, phrase(false, false)));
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
        // "My documents" asks for a list, which the assistant may know.
        "document" | "doc" => Some(Document),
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
    "once",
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
        "search",
        "tool",
    ];
    // Words that may stand alone before the source; after "the" or "my" any may.
    const PLAIN: &[&str] = &[
        "a", "an", "one", "all", "any", "some", "new", "newest", "latest", "last", "recent",
        "unread", "google", "shared", "work", "personal",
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
        while words.get(next).is_some_and(|w| ITEMS.contains(&w.as_str())) {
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
    ["the", "my", "our", "your"].contains(&word)
}

/// The sources `question` asks to look something up in, each with whether it
/// is asked as "can you …".
///
/// What: the first paragraph, sentence by sentence, up to pasted text. The
/// source must be the verb's object or the place to look.
fn asked(question: &str) -> Vec<(Source, bool)> {
    let mut out = Vec::new();
    let text = owner_question(question).trim_start();
    let first = PARAGRAPH_END.split(text).next().unwrap_or_default();
    // Before the cut into sentences: a quoted text can hold a sentence end.
    let first = QUOTED.replace_all(first, " QTEXT ");
    for sentence in SENTENCE_END.split(&first) {
        // What follows a colon can be a pasted text, in the same line too.
        let colon = sentence.trim_end().ends_with(':') || sentence.contains(": ");
        if colon || PASTED.is_match(sentence) {
            break;
        }
        out.extend(asked_in(sentence));
    }
    out
}

/// [`asked`] for one sentence.
fn asked_in(sentence: &str) -> Vec<(Source, bool)> {
    let Some(start) = START.captures(sentence) else {
        return Vec::new();
    };
    let Some(verb) = start.name("verb") else {
        return Vec::new();
    };
    if OTHER_WORK.is_match(sentence) {
        return Vec::new();
    }
    let ability = start.name("ability").is_some();
    let named: Vec<Source> = phrases(&sentence[..verb.start()], false)
        .iter()
        .chain(&phrases(&sentence[verb.end()..], true))
        .filter(|p| p.read)
        .filter_map(source_in)
        .collect();
    // "The document in Drive" is one lookup, in Drive.
    let store = named.iter().any(|s| *s != Document);
    if !store && ELSEWHERE.is_match(sentence) {
        return Vec::new();
    }
    named
        .into_iter()
        .filter(|s| !store || *s != Document)
        .map(|s| (s, ability))
        .collect()
}

/// A reply that opens with "yes" or "done".
static YES: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^\W*(?:(?P<yes>yes)|(?:all\s+)?done)\b"));

/// What a "yes" can say in place of "I did it": a question back, an ability,
/// a promise or a condition.
static NOT_DONE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\?|\bI\s+(?:can|could|will|would)\b|\bI['’]ll\b|\b(?:tell|send|give) me\b|\blet me (?:check|find|look|open|read|search)\b|\b(?:please|I need|if you|going to)\b",
    )
});

/// A statement that something was searched, opened, found, read or checked,
/// or that it worked.
static DID: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?im)\bI(?:['’]ve|\s+have)?\s+(?:(?:just|now|also|successfully)\s+)*(?:searched|opened|found|read|checked|looked)\b|\b(?:it|search|lookup|file|document)\s+(?:worked|opened|succeeded|was\s+(?:searched|opened|found|read|checked))\b|^\W*(?:searched|opened|found|checked)\b",
    )
});

/// A word before the statement that makes it no statement: "once I've
/// checked".
static CONDITION: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)\b(?:if|when|once|until|after|before|whether|unless|would|could|can|should|will)\b")
});

/// A reply that is no success claim, whatever else it says: a refusal, an
/// answer from the history, one from the engine's own document search or the
/// knowledge store, a question form for the owner, or one that already says
/// that no call ran.
static NO_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?im)\b(?:can(?:['’]t|not)|unable|not able|no (?:\w+ )?(?:access|tool)|not connected|not available|unavailable|failed)\b",
        r"|\b(?:couldn|didn|haven|don)['’]t (?:access|actually|be\b|been able|check|have|look|open|read|reach|run|search)",
        r"|\b(?:could|did|have|do) not (?:access|actually|be\b|been able|check|have|look|open|read|reach|run|search)",
        r"|\bread[- ](?:access|only|permissions?|rights)\b",
        r"|\b(?:earlier|already|previous(?:ly)?|last (?:time|search)|yesterday|history|conversation|I remember|from memory)\b",
        r"|\bas I (?:said|mentioned)\b|\byou (?:told|said|sent|pasted|gave|shared)\b",
        r"|\bOKG\b|\bknowledge[- ](?:base|store)\b|/docs\?file=",
        r"|^```ta-request|\bran (?:successfully )?in this turn\b",
    ))
});

/// Whether `answer` claims that the lookup was done.
///
/// What: it opens with "yes" or "done", or holds a [`DID`] statement. A
/// "yes" to "can you …" (`ability`) answers what the assistant is able to do.
/// In doubt it is no claim.
/// Test: `super::tests::source_calls_tests::a_claimed_lookup_gets_the_line`,
/// `super::tests::source_calls_tests::a_reply_that_claims_no_success_gets_no_line`.
fn claims_success(answer: &str, ability: bool) -> bool {
    if NO_CLAIM.is_match(answer) {
        return false;
    }
    // A quoted text is not the assistant's statement.
    let text = QUOTED.replace_all(answer, " QTEXT ");
    let yes = YES
        .captures(&text)
        .is_some_and(|c| !(ability && c.name("yes").is_some()));
    if yes && !NOT_DONE.is_match(&text) {
        return true;
    }
    let end = ['.', '?', '!', '\n'];
    DID.find_iter(&text).any(|did| {
        let before = &text[..did.start()];
        let before = &before[before.rfind(end).map_or(0, |at| at + 1)..];
        let after = &text[did.end()..];
        let question = after
            .find(end)
            .is_some_and(|at| after[at..].starts_with('?'));
        !question && !CONDITION.is_match(before)
    })
}

/// `answer`, with one line for each source `question` asks to look something
/// up in when the answer claims that it was done and no call read the source.
///
/// Why: #13309 — the owner takes "yes" as the outcome of a lookup, and a
/// later turn reads it back as a fact.
/// What: see the module docs. The answer's own words are never changed. A
/// failed call is a call. A tool that [`sources_of`] does not know may have
/// read the source. With a file sent (`file`), a request for a document may
/// mean that file (#14330), so it gets no line.
/// Test: `super::tests::source_calls_tests::a_claimed_lookup_gets_the_line`,
/// `super::tests::source_calls_tests::a_reply_that_claims_no_success_gets_no_line`,
/// `super::tests::source_calls_tests::a_request_that_asks_for_no_lookup_gets_no_line`,
/// `super::tests::source_calls_tests::a_yes_to_an_ability_question_gets_no_line`,
/// `super::tests::source_calls_tests::any_call_to_the_named_source_counts`,
/// `super::tests::source_calls_tests::the_replys_own_words_are_never_changed`.
pub(super) fn noted(
    answer: String,
    question: &str,
    calls: &[ToolCallRecord],
    file: bool,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    for (source, ability) in asked(question) {
        let called = calls
            .iter()
            .any(|call| sources_of(&call.name).is_none_or(|read| read.contains(&source)));
        if called || (file && source == Document) || !claims_success(&answer, ability) {
            continue;
        }
        let line = source.line();
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return answer;
    }
    tracing::warn!("ask: a claimed lookup had no call; line added");
    with_note(&answer, &lines.join(" "))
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
        noted(answer, question, &turn.calls, turn.file.is_some())
    }
}
