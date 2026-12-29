//! The one line the presence dialog shows for a write action.
//!
//! Why: the owner approves what the dialog says, so it names the action and
//! the facts he knows it by.
//! What: [`prompt_line`] writes one line of at most [`LIMIT`] characters from
//! the exact payload or arguments of an action; [`stored_line`] first checks
//! the stored payload against its recorded hash. Each fact is shown with
//! hidden characters, line breaks and unusual spaces as codes; what does not
//! fit is counted in words. An action whose facts cannot be read has no line.
//! Test: `crate::ask::tests::approval_prompt_tests` — the whole module.

use chrono::{DateTime, NaiveDate, Timelike};
use serde_json::Value;

use super::{escaped, payload_hash};
use crate::ask::calendar::{self, CALENDAR_TOOL_NAME, CalendarRequest};
use crate::ask::invite::KIND_INVITE_PRIVATE_COPY;
use crate::ask::mail::SEND_MAIL_KIND;
use crate::ask::owner_event::KIND_OWNER_EVENT_RESCHEDULE;
use crate::ask::save_markdown::gated::{KIND_PROJECT_SAVE, KIND_RESTORE};
use crate::ask::tasks::TASKS_TOOL_NAME;
use crate::ask::tools::google_create::{
    DRIVE_CREATE_TOOL_NAME, GMAIL_DRAFT_TOOL_NAME, NewFile, parse_create, parse_draft,
};
use crate::ask::workspace_edit::{
    self, EditRequest, KIND_DOC_APPEND, KIND_DOC_REPLACE, KIND_SHEET_WRITE,
    WORKSPACE_EDIT_TOOL_NAME,
};

/// The most characters of a line; the dialog cuts a longer one.
pub(crate) const LIMIT: usize = 120;

/// Room that always holds a cut value and the count of what was left out.
const MIN_CUT: usize = 24;

/// The most characters one field of an action without its own form takes.
const FIELD: usize = 40;

/// The most characters of a file id; one of Google's fits whole.
const FILE_ID: usize = 50;

/// The characters of an id that yields its room to other text.
const SHORT_ID: usize = 11;

/// Said of a write that names its event or task only by id.
const NO_TITLE: &str = "; title not recorded";

/// A line, or why the facts could not be read.
type Line = Result<String, String>;

/// One entry of a counted list: a label (may be empty) and its value.
type Item = (String, String);

/// [`prompt_line`] of a stored proposal of `kind`.
///
/// What: refuses a proposal with no stored payload, and a payload whose hash
/// is not `sha256`, the one the approval binds.
/// Test: `crate::ask::tests::chat_owner_presence_tests::the_prompt_text_comes_from_the_stored_action`.
pub(super) fn stored_line(kind: &str, payload: Option<&Value>, sha256: &str) -> Line {
    let payload = payload.ok_or("the stored action holds no facts to show")?;
    if payload_hash(payload) != sha256 {
        return Err("the stored facts do not match the action".into());
    }
    prompt_line(kind, payload)
}

/// The dialog line of a handoff: its target, then its task.
/// Test: `crate::handoff::tests::proof_tests::the_handoff_prompt_names_the_target_and_the_task`.
pub(crate) fn handoff_line(target: &str, task: &str) -> String {
    around(&format!("Hand off to {target}: "), task, "")
}

/// The dialog line for the action or tool `kind` with exactly `facts`.
///
/// What: one form per known kind; any other kind shows its name and its
/// fields. A field the form does not show is counted, a field it does not
/// know included. `Err` names the fact that could not be read.
/// Test: `crate::ask::tests::approval_prompt_tests::each_kind_names_the_action_and_its_facts`,
/// `crate::ask::tests::approval_prompt_tests::a_field_the_line_does_not_show_is_counted`,
/// `crate::ask::tests::approval_prompt_tests::unreadable_facts_give_no_line`.
pub(crate) fn prompt_line(kind: &str, facts: &Value) -> Line {
    match kind {
        SEND_MAIL_KIND => {
            let who = [people(facts, "to")?, people(facts, "cc")?].concat();
            let left = unshown(facts, &["to", "cc", "subject", "body"]);
            let subject = Some(text(facts, "subject")?);
            mail_line("Send a mail to ", &who, subject, text(facts, "body")?, left)
        }
        GMAIL_DRAFT_TOOL_NAME => {
            let draft = parse_draft(facts)?;
            let mut who = addresses("to", &draft.to);
            who.extend(addresses("cc", draft.cc.as_deref().unwrap_or("")));
            who.extend(addresses("bcc", draft.bcc.as_deref().unwrap_or("")));
            let subject = Some(draft.subject.as_str()).filter(|s| !s.is_empty());
            let left = unshown(facts, &["to", "cc", "bcc", "subject", "body"]);
            mail_line("Draft a mail to ", &who, subject, &draft.body, left)
        }
        CALENDAR_TOOL_NAME => calendar_line(facts),
        KIND_OWNER_EVENT_RESCHEDULE => {
            let when = span(text(facts, "start")?, text(facts, "end")?)?;
            let was = span(text(facts, "current_start")?, text(facts, "current_end")?)?;
            // Its current start only, so the title keeps room.
            let was = was.split(" to ").next().unwrap_or_default();
            // The title names the event, so its id is not counted.
            let shown = [
                "title",
                "event_id",
                "start",
                "end",
                "current_start",
                "current_end",
            ];
            let rest = more(unshown(facts, &shown));
            let tail = format!(" to {when}, was {was}; no guests{rest}");
            Ok(around("Move event ", text(facts, "title")?, &tail))
        }
        KIND_INVITE_PRIVATE_COPY => invite_line(facts),
        WORKSPACE_EDIT_TOOL_NAME => match workspace_edit::parse_request(facts)? {
            // The payload holds every field that decides the write; the
            // request parser refuses an argument it does not know.
            EditRequest::Write { op, .. } => prompt_line(op.kind(), &op.payload("")),
            _ => Err("the action is not a write".into()),
        },
        KIND_DOC_APPEND => {
            let file = middle(text(facts, "file_id")?, FILE_ID);
            let rest = more(unshown(facts, &["file_id", "text"]));
            let lead = format!("Add to Google Doc id {file}: ");
            Ok(around(&lead, text(facts, "text")?, &rest))
        }
        KIND_DOC_REPLACE => {
            let new = text(facts, "replace")?;
            let find = fit(text(facts, "find")?, MIN_CUT, true);
            let lead = format!("Replace {find} with ");
            let place = " in Google Doc id ";
            let rest = more(unshown(facts, &["file_id", "find", "replace"]));
            // The new text keeps its room first; the id takes what is left.
            let kept = width(&lead) + width(&fit(new, FIELD, true)) + width(place) + width(&rest);
            let room = LIMIT.saturating_sub(kept).clamp(SHORT_ID, FILE_ID);
            let file = middle(text(facts, "file_id")?, room);
            Ok(around(&lead, new, &format!("{place}{file}{rest}")))
        }
        KIND_SHEET_WRITE => {
            let rows = facts.get("values").and_then(Value::as_array);
            let rows = rows.ok_or("its `values` could not be read")?.len();
            let file = middle(text(facts, "file_id")?, FILE_ID);
            let rest = more(unshown(facts, &["file_id", "range", "values"]));
            let tail = format!(" of Google Sheet id {file}{rest}");
            let lead = format!("Write {} to ", count(rows, "row"));
            Ok(around(&lead, text(facts, "range")?, &tail))
        }
        DRIVE_CREATE_TOOL_NAME => {
            let (what, title) = parse_create(facts)?;
            let lead = match what {
                NewFile::Doc => "Create Google Doc ",
                NewFile::Folder => "Create Drive folder ",
            };
            let rest = more(unshown(facts, &["kind", "title"]));
            Ok(around(lead, &title, &format!(" in My Drive{rest}")))
        }
        KIND_PROJECT_SAVE => {
            let path = text(facts, "path")?;
            let (folder, name) = path
                .rsplit_once('/')
                .ok_or("its folder could not be read")?;
            let lead = format!(
                "Save file {} in folder {}",
                fit(name, 32, true),
                fit(folder, MIN_CUT, true)
            );
            // The folder names the category; the hash and size are of the content.
            let sums = ["category", "content_sha256", "bytes"];
            let left = unshown(facts, &[&["root", "path", "content"][..], &sums].concat());
            let content = length(text(facts, "content")?);
            Ok(placed(&lead, " of ", text(facts, "root")?, &content, left))
        }
        KIND_RESTORE => {
            let lead = format!(
                "Restore file {} to revision {}",
                fit(text(facts, "file")?, 26, true),
                fit(text(facts, "revision")?, MIN_CUT, false)
            );
            // The hashes are of the revision named and of the file replaced.
            let shown = [
                "file",
                "revision",
                "session",
                "revision_sha256",
                "current_sha256",
            ];
            let left = unshown(facts, &shown);
            let place = " in the saved files of ";
            Ok(placed(&lead, place, text(facts, "session")?, "", left))
        }
        TASKS_TOOL_NAME => task_line(facts),
        other => {
            let lead = format!("Run {}: ", fit(other, FIELD, false));
            Ok(fields_line(&lead, facts, &[], ""))
        }
    }
}

/// How many fields of `facts` are set, outside `shown` and outside the
/// action, the account and the calendar it runs as.
fn unshown(facts: &Value, shown: &[&str]) -> usize {
    let stated = ["action", "account", "calendar_id"];
    let empty = |value: &Value| match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(entries) => entries.is_empty(),
        _ => false,
    };
    facts.as_object().map_or(0, |map| {
        map.iter()
            .filter(|(key, value)| {
                let key = key.as_str();
                !stated.contains(&key) && !shown.contains(&key) && !empty(value)
            })
            .count()
    })
}

/// `; N more fields`, or nothing for none.
fn more(n: usize) -> String {
    match n {
        0 => String::new(),
        n => format!("; {n} more field{}", plural(n)),
    }
}

/// The length of a text that the line does not show, or that it is empty.
fn length(text: &str) -> String {
    match text.chars().count() {
        0 => "; no text".to_string(),
        n => format!("; text of {}", count(n, "character")),
    }
}

/// `lead`, then `place` and `value`, then `tail` and the count of the `left`
/// fields. With no room for `value` it is one of the counted fields.
/// Test: `crate::ask::tests::approval_prompt_tests::the_count_of_unknown_fields_stays_in_a_full_line`.
fn placed(lead: &str, place: &str, value: &str, tail: &str, left: usize) -> String {
    let (lead_in, rest) = (format!("{lead}{place}"), format!("{tail}{}", more(left)));
    let room = LIMIT.saturating_sub(width(&lead_in) + width(&rest));
    if room >= MIN_CUT || width(&fit(value, LIMIT, true)) <= room {
        return around(&lead_in, value, &rest);
    }
    format!("{lead}{tail}{}", more(left + 1))
}

/// The line of a private invite copy. The place and the join link are named
/// when the whole title still fits, before the guests; else they are counted.
/// Test: `crate::ask::tests::approval_prompt_tests::an_invite_copy_names_its_place_and_link_when_they_fit`.
fn invite_line(facts: &Value) -> Line {
    let when = span(text(facts, "start")?, text(facts, "end")?)?;
    let title = text(facts, "title")?;
    let is = |key: &str| facts.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut shown = vec!["title", "start", "end"];
    // The line says "private" and "no guests"; another value counts.
    let said = [
        ("visibility", "private"),
        ("attendees", "none"),
        ("notify", "nobody"),
    ];
    shown.extend(said.iter().filter(|(k, v)| is(k) == *v).map(|(k, _)| *k));
    let left = unshown(facts, &shown);
    let mut named = vec![("location", "place"), ("join_link", "join link")];
    named.retain(|(key, _)| !is(key).trim().is_empty());
    let words: Vec<&str> = named.iter().map(|(_, word)| *word).collect();
    let with = format!(", with {}", words.join(" and "));
    let rest = left - words.len();
    let full = [
        format!("{with}; no guests{}", more(rest)),
        format!("{with}{}", more(rest + 1)),
    ];
    let taken = width("Add private copy of , ") + width(&when) + width(&fit(title, LIMIT, true));
    let fits = |tail: &&String| !words.is_empty() && taken + width(tail) <= LIMIT;
    let counted = format!("; no guests{}", more(left));
    let tail = full.iter().find(fits).unwrap_or(&counted);
    Ok(around(
        "Add private copy of ",
        title,
        &format!(", {when}{tail}"),
    ))
}

/// `lead`, the recipients, the subject, the length of `body` and the count of
/// the `left` fields. When that shows an address or the subject whole, the
/// text is one of the counted fields instead.
/// Test: `crate::ask::tests::approval_prompt_tests::a_mail_to_many_people_shows_an_address`.
fn mail_line(lead: &str, who: &[Item], subject: Option<&str>, body: &str, left: usize) -> Line {
    if who.is_empty() {
        return Err("its recipients could not be read".into());
    }
    let middle = subject.map_or("; no subject", |_| "; subject ");
    let rests = [format!("{}{}", length(body), more(left)), more(left + 1)];
    let choices = if body.is_empty() { 1 } else { 2 };
    let lines = rests.iter().take(choices).map(|rest| {
        let room = LIMIT.saturating_sub(width(lead) + width(middle) + width(rest));
        let [names, subject] = share(who, "recipient", subject, MIN_CUT, room);
        let cuts = (is_cut(&names), is_cut(&subject));
        (cuts, format!("{lead}{names}{middle}{subject}{rest}"))
    });
    // Of equal lines the first one, with the length, is taken.
    let best = lines.min_by_key(|(cuts, _)| *cuts);
    best.map(|(_, line)| line)
        .ok_or_else(|| "its text could not be read".into())
}

/// The people `who` and the quoted `name` of the thing (a title, a subject or
/// an id) in `room` characters. The name keeps `kept` of them, or half of that
/// when an address would be cut.
/// Test: `crate::ask::tests::approval_prompt_tests::a_line_with_people_always_shows_an_address`.
fn share(who: &[Item], noun: &str, name: Option<&str>, kept: usize, room: usize) -> [String; 2] {
    let named = |max: usize| name.map_or_else(String::new, |name| fit(name, max, true));
    let left_by = |name: &str| room.saturating_sub(width(name));
    let beside = |kept: usize| list(who, left_by(&named(kept)), noun, LIMIT);
    let mut names = beside(kept);
    if is_cut(&names) {
        names = beside(kept / 2);
    }
    let name = named(left_by(&names));
    [names, name]
}

/// The line of an `own_calendar` write: title, time, guests, and a count of
/// the other fields it sets. It says when no title is recorded, unless a guest
/// needs that room.
/// Test: `crate::ask::tests::approval_prompt_tests::a_changed_event_shows_its_guest`,
/// `crate::ask::tests::approval_prompt_tests::a_write_that_gives_no_title_says_so`.
fn calendar_line(args: &Value) -> Line {
    let (id, fields) = match calendar::parse_request(args)? {
        CalendarRequest::Create { fields } => (None, fields),
        CalendarRequest::Update { event_id, fields } => (Some(event_id), fields),
        CalendarRequest::Delete { event_id } => {
            let rest = more(unshown(args, &["event_id"]));
            let tail = format!(" (its title, time and guests are not recorded){rest}");
            return Ok(around("Delete calendar event id ", &event_id, &tail));
        }
        CalendarRequest::List { .. } => return Err("the action is not a write".into()),
    };
    let event = fields.get("event").or_else(|| fields.get("updates"));
    let title = event.and_then(|e| e.get("summary")).and_then(Value::as_str);
    let moved = match (fields.get("start_time"), fields.get("end_time")) {
        (Some(_), Some(_)) => Some(span(
            text(&fields, "start_time")?,
            text(&fields, "end_time")?,
        )?),
        _ => None,
    };
    let mut guests = people(&fields, "attendees")?;
    // An event id counts here unless the line shows it.
    let mut left = unshown(args, &["summary", "start", "end", "attendees"]);
    let when = format!(", {}", moved.as_deref().unwrap_or("time unchanged"));
    let (lead, name, kept, note) = match (&id, title) {
        (None, Some(title)) => ("Create event ", title, MIN_CUT, ""),
        (Some(_), Some(title)) => ("Change event to ", title, MIN_CUT, ""),
        (Some(id), None) => {
            left = left.saturating_sub(1);
            ("Change event id ", id.as_str(), SHORT_ID, NO_TITLE)
        }
        (None, None) => return Err("its title could not be read".into()),
    };
    if guests.is_empty() {
        let unset = id.as_ref().map_or("none", |_| "unchanged");
        guests.push((String::new(), unset.to_string()));
    }
    let middle = format!("{when}; guests ");
    let shown = |rest: &str| {
        let room = LIMIT.saturating_sub(width(lead) + width(&middle) + width(rest));
        share(&guests, "guest", Some(name), kept, room)
    };
    let mut rest = format!("{}{note}", more(left));
    let [mut names, mut name] = shown(&rest);
    if !note.is_empty() && is_cut(&names) {
        // The note gives way to the guests; the line still says "event id".
        rest = more(left);
        [names, name] = shown(&rest);
    }
    Ok(format!("{lead}{name}{middle}{names}{rest}"))
}

/// The line of an `own_tasks` write. It says when no title is recorded; the
/// arguments that a complete or a delete does not use are only counted.
/// Test: `crate::ask::tests::approval_prompt_tests::a_write_that_gives_no_title_says_so`.
fn task_line(facts: &Value) -> Line {
    let unused = ["title", "notes", "due"];
    let (lead, hidden) = match facts.get("action").and_then(Value::as_str) {
        Some("create") => ("Create a task: ", &unused[..0]),
        Some("update") => ("Change a task: ", &unused[..0]),
        Some("complete") => ("Complete a task: ", &unused[..]),
        Some("delete") => ("Delete a task: ", &unused[..]),
        _ => return Err("its `action` could not be read".into()),
    };
    let title = facts.get("title").and_then(Value::as_str);
    let titled = hidden.is_empty() && title.is_some_and(|title| !title.trim().is_empty());
    let set = |key: &&&str| facts.get(**key).is_some_and(|value| !value.is_null());
    let count = more(hidden.iter().filter(set).count());
    let tail = format!("{count}{}", if titled { "" } else { NO_TITLE });
    let hidden = [&["action"][..], hidden].concat();
    Ok(fields_line(lead, facts, &hidden, &tail))
}

/// `lead`, then each field of `facts`, title and due date first, without the
/// fields `hidden`, then `tail`.
fn fields_line(lead: &str, facts: &Value, hidden: &[&str], tail: &str) -> String {
    let shown = |value: &Value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    let items: Vec<Item> = match facts {
        Value::Object(map) => {
            let rank = |key: &str| match key {
                "title" => 0,
                "due" => 1,
                "task_id" => 2,
                _ => 3,
            };
            let mut fields: Vec<(&String, &Value)> = map
                .iter()
                .filter(|(key, _)| !hidden.contains(&key.as_str()))
                .collect();
            fields.sort_by_key(|(key, _)| rank(key));
            let label = |key: &str| format!("{} ", fit(key, MIN_CUT, false));
            fields
                .into_iter()
                .map(|(key, value)| (label(key), shown(value)))
                .collect()
        }
        other => vec![(String::new(), shown(other))],
    };
    let room = LIMIT.saturating_sub(width(lead) + width(tail));
    format!("{lead}{}{tail}", list(&items, room, "field", FIELD))
}

/// `lead`, `value` quoted in the room the rest leaves, then `tail`.
fn around(lead: &str, value: &str, tail: &str) -> String {
    let room = LIMIT.saturating_sub(width(lead) + width(tail));
    format!("{lead}{}{tail}", fit(value, room, true))
}

/// The string `key` of `facts`.
fn text<'a>(facts: &'a Value, key: &str) -> Result<&'a str, String> {
    let value = facts.get(key).and_then(Value::as_str);
    value.ok_or_else(|| format!("its `{key}` could not be read"))
}

/// The id `value` in at most `max` characters: whole, or its first and last
/// characters around an ellipsis.
/// Test: `crate::ask::tests::approval_prompt_tests::a_replacement_shows_beside_a_long_id_and_search_text`.
fn middle(value: &str, max: usize) -> String {
    let total = value.chars().count();
    if total <= max || !value.chars().all(plain) {
        return fit(value, max, false);
    }
    let kept = (max - 1) / 2;
    let head: String = value.chars().take(kept).collect();
    let tail: String = value.chars().skip(total - kept).collect();
    format!("{head}\u{2026}{tail}")
}

/// The addresses in `key` of `facts`, a comma-separated string or a list of
/// strings; none when the key is absent.
fn people(facts: &Value, key: &str) -> Result<Vec<Item>, String> {
    let unread = || format!("its `{key}` could not be read");
    match facts.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(all)) => Ok(addresses(key, all)),
        Some(Value::Array(entries)) => {
            let mut out = Vec::with_capacity(entries.len());
            for entry in entries {
                out.extend(addresses(key, entry.as_str().ok_or_else(unread)?));
            }
            Ok(out)
        }
        Some(_) => Err(unread()),
    }
}

/// Each address of the comma-separated `all`, labelled when `key` is a copy.
fn addresses(key: &str, all: &str) -> Vec<Item> {
    let label = match key {
        "cc" | "bcc" => format!("{key} "),
        _ => String::new(),
    };
    all.split(',')
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .map(|address| (label.clone(), address.to_string()))
        .collect()
}

/// As many of `items` as fit in `max`, in order, then how many more there
/// are; when not even the first fits, it is cut. The first always shows.
/// Test: `crate::ask::tests::approval_prompt_tests::a_long_line_counts_what_it_leaves_out`.
fn list(items: &[Item], max: usize, noun: &str, each: usize) -> String {
    let Some((label, first)) = items.first() else {
        return format!("no {noun}s");
    };
    let more = |left: usize| match left {
        0 => String::new(),
        n => format!(" and {n} more {noun}{}", plural(n)),
    };
    // Never more items than the line has characters.
    let first_items = items.iter().take(LIMIT);
    let shown: Vec<String> = first_items
        .map(|(label, value)| format!("{label}{}", fit(value, each, false)))
        .collect();
    let line = |n: usize| format!("{}{}", shown[..n].join(", "), more(items.len() - n));
    let mut lines = (1..=shown.len()).rev().map(line);
    let whole = lines.find(|line| width(line) <= max);
    whole.unwrap_or_else(|| {
        let tail = match items.len() - 1 {
            // The line says before the names that they are people.
            n if n > 0 && each == LIMIT => format!(" and {n} more"),
            n => more(n),
        };
        let room = max.saturating_sub(width(label) + width(&tail)).min(each);
        let mut shown = fit(first, room, false);
        if room < FIELD && is_cut(&shown) {
            // More of the value instead of the count of its characters.
            shown = fit(first, room.min(MIN_CUT - 1), false);
        }
        format!("{label}{shown}{tail}")
    })
}

/// `value` as shown, in quotes when `quote` or when it is not one plain word,
/// cut to `max` characters with the count of the characters left out; below
/// [`MIN_CUT`] an ellipsis alone marks the cut.
///
/// What: every character is shown as [`codes`] shows it, and a code is never
/// split. The result is longer than `max` only when `max` is too small for
/// the mark itself.
/// Test: `crate::ask::tests::approval_prompt_tests::a_long_line_counts_what_it_leaves_out`,
/// `crate::ask::tests::approval_prompt_tests::hidden_characters_and_breaks_are_shown_as_codes`.
fn fit(value: &str, max: usize, quote: bool) -> String {
    let mark = if quote || value.is_empty() || !value.chars().all(plain) {
        "\""
    } else {
        ""
    };
    let whole = format!("{mark}{}{mark}", codes(value));
    if width(&whole) <= max {
        return whole;
    }
    let total = value.chars().count();
    let cut = |kept: usize| {
        let head: String = value.chars().take(kept).collect();
        let head = format!("{mark}{}\u{2026}{mark}", codes(&head));
        if max < MIN_CUT {
            return head;
        }
        format!("{head} (+{})", count(total - kept, "character"))
    };
    let mut best = cut(0);
    for kept in 1..total.min(max) {
        let longer = cut(kept);
        if width(&longer) > max {
            break;
        }
        best = longer;
    }
    best
}

/// Whether the text `shown` carries the mark of a cut.
fn is_cut(shown: &str) -> bool {
    shown.contains('\u{2026}')
}

/// Whether `c` may stand in a value shown without quotes.
fn plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || "@.-_+:/".contains(c)
}

/// `value` with hidden characters as the chat shows them ([`escaped`]), and
/// as a code too: each line break, tab or space other than U+0020, each
/// double quote or its look-alike, and each backslash. So a value stays one
/// line, only its own quotes end it, and a backslash always starts a code.
/// Test: `crate::ask::tests::approval_prompt_tests::quotes_and_backslashes_are_shown_as_codes`.
fn codes(value: &str) -> String {
    let coded = |c: char| match u32::from(c) {
        // The double quotes U+201C to U+201F, the double prime and the
        // full-width quote.
        0x201C..=0x201F | 0x2033 | 0xFF02 => true,
        _ => c == '"' || c == '\\' || (c != ' ' && c.is_whitespace()),
    };
    value
        .chars()
        .map(|c| {
            if coded(c) {
                format!("\\u{{{:x}}}", u32::from(c))
            } else {
                escaped(&c.to_string())
            }
        })
        .collect()
}

/// `start` to `end`, RFC 3339 times or whole days, as the owner reads them:
/// the end in the offset of the start, its date only when it differs.
/// Test: `crate::ask::tests::approval_prompt_tests::a_time_shows_its_date_and_offset`.
fn span(start: &str, end: &str) -> Line {
    let day = |raw: &str| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok();
    if let (Some(from), Some(until)) = (day(start), day(end)) {
        return Ok(format!("all day from {from} until {until}"));
    }
    let time = |raw: &str| {
        DateTime::parse_from_rfc3339(raw).map_err(|_| "its time could not be read".to_string())
    };
    let from = time(start)?;
    let to = time(end)?.with_timezone(from.offset());
    let clock = if from.second() == 0 && to.second() == 0 {
        "%H:%M"
    } else {
        "%H:%M:%S"
    };
    let dated = format!("%Y-%m-%d {clock}");
    let until = if from.date_naive() == to.date_naive() {
        clock
    } else {
        dated.as_str()
    };
    Ok(format!(
        "{} to {} ({})",
        from.format(&dated),
        to.format(until),
        from.offset()
    ))
}

/// `n` and `noun`, in the plural unless `n` is 1.
fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", plural(n))
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The characters `text` takes in the dialog.
fn width(text: &str) -> usize {
    text.chars().count()
}
