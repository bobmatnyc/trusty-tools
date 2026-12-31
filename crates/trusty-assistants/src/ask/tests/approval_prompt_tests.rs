//! The line the presence dialog shows for a write action.
//!
//! What: one expected line per kind of action, the length limit with its
//! counts, hidden characters as codes, and facts that cannot be read. The
//! gate tests are in `super::chat_owner_presence_tests`.
//! Test: this module IS the test surface.

use serde_json::{Value, json};

use crate::ask::approval::prompt::{LIMIT, handoff_line, prompt_line};
use crate::handoff::approval_gate::prompt_text;

const DOC: &str = "1AbCdEfGhIjKlMnOp";

fn mail(to: Value, subject: &str) -> Value {
    json!({"to": to, "subject": subject, "body": "Noon?"})
}

/// The line of `kind` with `facts`, which must be readable, fit the limit and
/// reach the dialog whole.
fn line(kind: &str, facts: &Value) -> String {
    let line = prompt_line(kind, facts).expect("readable facts");
    assert!(line.chars().count() <= LIMIT, "{line}");
    let dialog = prompt_text("wa-1", &line);
    assert_eq!(dialog, format!("approve request `wa-1`: {line}"));
    line
}

/// Each kind of action names itself and the facts the owner knows it by.
#[test]
fn each_kind_names_the_action_and_its_facts() {
    let cases = [
        (
            "send_mail",
            json!({"to": "foo@example.com", "cc": "eve@example.com", "subject": "Lunch",
                   "body": "Noon?"}),
            "Send a mail to foo@example.com, cc eve@example.com; subject \"Lunch\"; \
             text of 5 characters"
                .to_string(),
        ),
        (
            "gmail_draft",
            json!({"to": "foo@example.com"}),
            "Draft a mail to foo@example.com; no subject; no text".to_string(),
        ),
        (
            "own_calendar",
            json!({"action": "create", "summary": "Team sync",
                   "start": "2026-10-01T10:00:00+02:00", "end": "2026-10-01T10:30:00+02:00",
                   "attendees": ["ada@example.com", "foo@example.com"]}),
            "Create event \"Team sync\", 2026-10-01 10:00 to 10:30 (+02:00); \
             guests ada@example.com, foo@example.com"
                .to_string(),
        ),
        (
            "own_calendar",
            json!({"action": "update", "event_id": "e1", "attendees": ["ada@example.com"]}),
            r#"Change event id "e1", time unchanged; guests ada@example.com; title not recorded"#
                .to_string(),
        ),
        (
            "own_calendar",
            json!({"action": "update", "event_id": "e1", "summary": "Sync", "location": "Roof"}),
            r#"Change event to "Sync", time unchanged; guests unchanged; 2 more fields"#
                .to_string(),
        ),
        (
            "own_calendar",
            json!({"action": "delete", "event_id": "e1"}),
            r#"Delete calendar event id "e1" (its title, time and guests are not recorded)"#
                .to_string(),
        ),
        (
            "owner_event.reschedule",
            json!({"title": "Dentist",
                   "current_start": "2026-12-14T09:00:00Z", "current_end": "2026-12-14T09:30:00Z",
                   "start": "2026-12-15T09:00:00Z", "end": "2026-12-15T09:30:00Z"}),
            "Move event \"Dentist\" to 2026-12-15 09:00 to 09:30 (+00:00), \
             was 2026-12-14 09:00; no guests"
                .to_string(),
        ),
        (
            "invite.private_copy",
            json!({"title": "Kickoff", "start": "2026-12-14", "end": "2026-12-15"}),
            "Add private copy of \"Kickoff\", \
             all day from 2026-12-14 until 2026-12-15; no guests"
                .to_string(),
        ),
        (
            "workspace_edit.doc_append",
            json!({"file_id": DOC, "text": "New line"}),
            format!(r#"Add to Google Doc id {DOC}: "New line""#),
        ),
        (
            "workspace_edit.doc_replace",
            json!({"file_id": DOC, "find": "old", "replace": "new"}),
            format!(r#"Replace "old" with "new" in Google Doc id {DOC}"#),
        ),
        (
            "workspace_edit.sheet_write",
            json!({"file_id": DOC, "range": "Sheet1!A1:A2", "values": [["a"], ["b"]]}),
            format!(r#"Write 2 rows to "Sheet1!A1:A2" of Google Sheet id {DOC}"#),
        ),
        (
            "workspace_edit",
            json!({"action": "append_doc", "file": DOC, "text": "New line"}),
            format!(r#"Add to Google Doc id {DOC}: "New line""#),
        ),
        (
            "drive_create",
            json!({"kind": "folder", "title": "Notes"}),
            r#"Create Drive folder "Notes" in My Drive"#.to_string(),
        ),
        (
            "save_markdown.project_file",
            json!({"root": "/work/acme", "path": "media/briefs/q4-1a2b.md", "content": "Hi"}),
            "Save file \"q4-1a2b.md\" in folder \"media/briefs\" of \"/work/acme\"; \
             text of 2 characters"
                .to_string(),
        ),
        (
            "save_markdown.restore_revision",
            json!({"file": "plan.md", "revision": "r1", "session": "thr_1"}),
            r#"Restore file "plan.md" to revision r1 in the saved files of "thr_1""#.to_string(),
        ),
        (
            "own_tasks",
            json!({"action": "delete", "task_id": "t1"}),
            "Delete a task: task_id t1; title not recorded".to_string(),
        ),
        (
            "post_note",
            json!({"body": "hi there"}),
            r#"Run post_note: body "hi there""#.to_string(),
        ),
    ];
    for (kind, facts, want) in cases {
        assert_eq!(line(kind, &facts), want, "{kind}");
    }
}

/// A long line stays in the limit, names the recipients first, and counts the
/// recipients, guests, fields and characters it leaves out.
#[test]
fn a_long_line_counts_what_it_leaves_out() {
    let people =
        |who: &str| -> Vec<String> { (1..=6).map(|n| format!("{who}{n}@example.com")).collect() };
    let shown = line("send_mail", &mail(json!(people("guest")), &"x".repeat(200)));
    let start = "Send a mail to guest1@example.com and 5 more recipients; subject \"xxx";
    assert!(shown.starts_with(start), "{shown}");
    let end = "x\u{2026}\" (+188 characters); text of 5 characters";
    assert!(shown.ends_with(end), "{shown}");
    assert_eq!(shown.chars().count(), LIMIT);

    // One address that does not fit is cut, and the subject still shows.
    let long = format!("{}@example.com", "a".repeat(80));
    let shown = line("send_mail", &mail(json!(long), "Hi"));
    let end = "a\u{2026} (+41 characters); subject \"Hi\"; text of 5 characters";
    assert!(shown.ends_with(end), "{shown}");

    let event = json!({"action": "create", "summary": "Team sync", "attendees": people("guest"),
                       "start": "2026-10-01T10:00:00Z", "end": "2026-10-01T10:30:00Z"});
    let shown = line("own_calendar", &event);
    let end = "; guests guest1@example.com and 5 more guests";
    assert!(shown.ends_with(end), "{shown}");

    let long = "y".repeat(39);
    let note = json!({"a": long, "b": long, "c": long, "d": long});
    let shown = line("post_note", &note);
    assert!(shown.ends_with(" and 2 more fields"), "{shown}");
}

/// A subject with a line break, a hidden character and look-alike spaces
/// stays one line and shows each of them as a code.
#[test]
fn hidden_characters_and_breaks_are_shown_as_codes() {
    let subject = "Hi\nrecipients: x\u{200b}\u{a0}\u{202e}\t\"";
    let shown = line("send_mail", &mail(json!("foo@example.com"), subject));
    let want = r#"Send a mail to foo@example.com; subject "Hi\u{a}recipients: x\u{200b}\u{a0}\u{202e}\u{9}\u{22}"; text of 5 characters"#;
    assert_eq!(shown, want);
}

/// A quote, its look-alikes and a backslash in a value are codes, so only the
/// value's own quotes end it; a typed code differs from a real one.
#[test]
fn quotes_and_backslashes_are_shown_as_codes() {
    let title = "a\\\" b\u{201c}\u{201d}\u{201e}\u{ff02} C:\\u{22}";
    let shown = line("drive_create", &json!({"kind": "doc", "title": title}));
    let want = r#"Create Google Doc "a\u{5c}\u{22} b\u{201c}\u{201d}\u{201e}\u{ff02} C:\u{5c}u{22}" in My Drive"#;
    assert_eq!(shown, want);
}

/// A mail names the length of its text in words; only a field that no form
/// knows is counted after it.
#[test]
fn a_mail_names_its_text_and_counts_an_unknown_field() {
    let mut mail = json!({"to": "foo@example.com", "subject": "Lunch", "body": "x".repeat(240)});
    let want = r#"Send a mail to foo@example.com; subject "Lunch"; text of 240 characters"#;
    assert_eq!(line("send_mail", &mail), want);
    mail["later_field"] = json!("x");
    let more = format!("{want}; 1 more field");
    assert_eq!(line("send_mail", &mail), more);
    mail["to"] = json!(["a@example.com", "b@example.com", "c@example.com"]);
    mail["subject"] = json!("s".repeat(300));
    let shown = line("send_mail", &mail);
    let end = "; text of 240 characters; 1 more field";
    assert!(shown.ends_with(end), "{shown}");
}

/// When long names fill the line, the folder or session gives way: the length
/// of the text and the count stay.
#[test]
fn the_count_of_unknown_fields_stays_in_a_full_line() {
    let long = "n".repeat(200);
    let file = json!({"root": format!("/{long}"), "path": format!("media/{long}/{long}.md"),
                      "content": "x".repeat(100_000), "later_field": "x"});
    let shown = line("save_markdown.project_file", &file);
    let end = "; text of 100000 characters; 2 more fields";
    assert!(shown.ends_with(end), "{shown}");
    let restore = json!({"file": long, "revision": long, "session": long, "later_field": "x"});
    let shown = line("save_markdown.restore_revision", &restore);
    assert!(shown.ends_with("; 2 more fields"), "{shown}");
}

/// The place and the join link are named while the title fits whole; a long
/// title keeps its room and they are counted.
#[test]
fn an_invite_copy_names_its_place_and_link_when_they_fit() {
    let mut invite = json!({"title": "Kickoff", "time_zone": "Europe/Berlin",
                            "start": "2026-12-14T09:00:00Z", "end": "2026-12-14T09:30:00Z",
                            "visibility": "private", "attendees": "none", "notify": "nobody",
                            "location": "Room 4", "join_link": "https://meet.example.com/x"});
    let want = "Add private copy of \"Kickoff\", 2026-12-14 09:00 to 09:30 (+00:00), \
                with place and join link; no guests; 1 more field";
    assert_eq!(line("invite.private_copy", &invite), want);
    // With less room the guests are counted.
    invite["title"] = json!("Kickoff with the team");
    let shown = line("invite.private_copy", &invite);
    let end = ", with place and join link; 2 more fields";
    assert!(shown.ends_with(end), "{shown}");
    invite["title"] = json!("t".repeat(60));
    let shown = line("invite.private_copy", &invite);
    assert!(shown.ends_with("; no guests; 3 more fields"), "{shown}");
}

/// A stored field that the line does not show is counted: the time zone of an
/// event, and a field that no form knows.
#[test]
fn a_field_the_line_does_not_show_is_counted() {
    let mut event = json!({"action": "create", "summary": "Team sync",
                           "start": "2026-10-01T10:00:00Z", "end": "2026-10-01T10:30:00Z"});
    assert!(line("own_calendar", &event).ends_with("; guests none"));
    event["time_zone"] = json!("Europe/Berlin");
    let shown = line("own_calendar", &event);
    assert!(shown.ends_with("; guests none; 1 more field"), "{shown}");

    let known = [
        (
            "send_mail",
            json!({"to": "foo@example.com", "subject": "Hi", "body": ""}),
        ),
        (
            "own_calendar",
            json!({"action": "delete", "event_id": "e1"}),
        ),
        (
            "owner_event.reschedule",
            json!({"title": "Dentist", "event_id": "e1",
                   "current_start": "2026-12-14T09:00:00Z", "current_end": "2026-12-14T09:30:00Z",
                   "start": "2026-12-15T09:00:00Z", "end": "2026-12-15T09:30:00Z"}),
        ),
        (
            "invite.private_copy",
            json!({"title": "Kickoff", "start": "2026-12-14", "end": "2026-12-15"}),
        ),
        (
            "workspace_edit.doc_append",
            json!({"file_id": DOC, "text": "New line"}),
        ),
        (
            "workspace_edit.doc_replace",
            json!({"file_id": DOC, "find": "old", "replace": "new"}),
        ),
        (
            "workspace_edit.sheet_write",
            json!({"file_id": DOC, "range": "Sheet1!A1", "values": [["a"]]}),
        ),
        (
            "save_markdown.project_file",
            json!({"root": "/work/acme", "path": "media/briefs/q4.md", "category": "briefs",
                   "content": "Hi", "content_sha256": "ab", "bytes": 2}),
        ),
        (
            "save_markdown.restore_revision",
            json!({"file": "plan.md", "revision": "r1", "session": "thr_1",
                   "revision_sha256": "ab", "current_sha256": "cd"}),
        ),
    ];
    for (kind, mut facts) in known {
        let before = line(kind, &facts);
        assert!(!before.contains("more field"), "{before}");
        facts["later_field"] = json!("x");
        assert_eq!(line(kind, &facts), format!("{before}; 1 more field"));
    }
}

/// A delete, and a change with no new title, say that no title is recorded; a
/// title in the arguments of a delete is only counted. An event id that does
/// not fit is cut, and the guest shows.
#[test]
fn a_write_that_gives_no_title_says_so() {
    let task = json!({"action": "delete", "task_id": "t1", "title": "Harmless"});
    let want = "Delete a task: task_id t1; 1 more field; title not recorded";
    assert_eq!(line("own_tasks", &task), want);
    let task = json!({"action": "update", "task_id": "t1", "due": "2026-12-12"});
    let want = "Change a task: due 2026-12-12, task_id t1; title not recorded";
    assert_eq!(line("own_tasks", &task), want);
    let task = json!({"action": "update", "task_id": "t1", "title": "Buy milk"});
    let want = r#"Change a task: title "Buy milk", task_id t1"#;
    assert_eq!(line("own_tasks", &task), want);

    let event = json!({"action": "update", "event_id": "abcdefghijklmnopqrstuvwxyz",
                       "attendees": ["ada@example.com"], "description": "Agenda",
                       "start": "2026-10-01T10:00:00+02:00", "end": "2026-10-01T10:30:00+02:00"});
    let want = "Change event id \"abcdefg\u{2026}\", 2026-10-01 10:00 to 10:30 (+02:00); \
                guests ada@example.com; 1 more field; title not recorded";
    assert_eq!(line("own_calendar", &event), want);
}

/// A new time for an event known only by a long id: the id is cut and the
/// guest shows whole. When that is not enough, the note on the title goes.
#[test]
fn a_changed_event_shows_its_guest() {
    let mut event = json!({"action": "update", "event_id": "abcdefghijklmnopqrstuvwxyz",
                           "attendees": ["long.address@example.com"],
                           "start": "2026-10-01T10:00:00+02:00",
                           "end": "2026-10-01T10:30:00+02:00"});
    let want = "Change event id \"abcdefghijkl\u{2026}\", 2026-10-01 10:00 to 10:30 (+02:00); \
                guests long.address@example.com; title not recorded";
    assert_eq!(line("own_calendar", &event), want);
    event["description"] = json!("Agenda");
    let want = "Change event id \"abcdefghijklmnopqr\u{2026}\", 2026-10-01 10:00 to 10:30 \
                (+02:00); guests long.address@example.com; 1 more field";
    assert_eq!(line("own_calendar", &event), want);
}

/// A mail and a draft to many people show an address and the subject; the
/// length of the text is counted when the subject needs its room.
#[test]
fn a_mail_to_many_people_shows_an_address() {
    let mut people = vec!["long.address@example.com".to_string()];
    people.extend((2..=12).map(|n| format!("guest{n}@example.com")));
    let subject = "Agenda for the quarterly review";
    let mut mail = json!({"to": people, "subject": subject, "body": "x".repeat(1500)});
    let want = "Send a mail to long.address@example.com and 11 more; \
                subject \"Agenda for the quarterly review\"; text of 1500 characters";
    assert_eq!(line("send_mail", &mail), want);
    let draft = json!({"to": people[..3].join(", "), "subject": subject,
                       "body": "x".repeat(1500)});
    let want = "Draft a mail to long.address@example.com and 2 more; \
                subject \"Agenda for the quarterly review\"; text of 1500 characters";
    assert_eq!(line("gmail_draft", &draft), want);
    mail["later_field"] = json!("x");
    let want = "Send a mail to long.address@example.com and 11 more recipients; \
                subject \"Agenda for the quarterly review\"; 2 more fields";
    assert_eq!(line("send_mail", &mail), want);
}

/// Checks the people part of `shown`, which starts after `lead`: the start of
/// the first address shows, and the addresses shown and counted are `total`.
/// The unnamed fields that the line counts must be `fields`.
fn check_people(shown: &str, lead: &str, total: usize, fields: usize) {
    let number = |text: &str| -> usize {
        let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().expect("a count")
    };
    let (_, rest) = shown.split_once(lead).expect("the people part");
    let people = rest.split("; ").next().expect("the people");
    assert!(people.starts_with("guest01"), "{shown}");
    let (names, more) = people.split_once(" and ").unwrap_or((people, "0"));
    assert_eq!(names.split(", ").count() + number(more), total, "{shown}");
    let counted = rest.split("; ").find(|part| part.contains(" more field"));
    assert_eq!(counted.map_or(0, number), fields, "{shown}");
}

/// The mail and the draft of `body` characters to `people` with `subject`
/// (none when empty); the mail with `unknown` fields that no form knows.
fn check_mails(people: &[String], subject: &str, body: usize, unknown: usize) {
    let text = "x".repeat(body);
    let mut mail = json!({"to": people, "subject": subject, "body": text});
    if unknown > 0 {
        mail["later_field"] = json!("x");
    }
    let draft = json!({"to": people.join(", "), "subject": subject, "body": text});
    for (kind, facts, unknown) in [("send_mail", mail, unknown), ("gmail_draft", draft, 0)] {
        let shown = line(kind, &facts);
        // The text is named, or it is one of the counted fields.
        let named = shown.contains("; text of ") || shown.contains("; no text");
        let fields = unknown + usize::from(!named);
        check_people(&shown, "a mail to ", people.len(), fields);
    }
}

/// The change of an event with an id of `id` characters, with `people`, a
/// `title` (none when empty) and `unknown` fields, at each kind of time.
fn check_events(people: &[String], title: &str, id: usize, unknown: usize) {
    let times = [
        ("", "time unchanged"),
        (
            "2026-10-01T10:30:00+02:00",
            "2026-10-01 10:00 to 10:30 (+02:00)",
        ),
        (
            "2026-10-02T00:30:00+02:00",
            "2026-10-01 10:00 to 2026-10-02 00:30 (+02:00)",
        ),
    ];
    for (end, when) in times {
        let mut event = json!({"action": "update", "event_id": "i".repeat(id),
                               "attendees": people});
        if !end.is_empty() {
            event["start"] = json!("2026-10-01T10:00:00+02:00");
            event["end"] = json!(end);
        }
        if !title.is_empty() {
            event["summary"] = json!(title);
        }
        if unknown > 0 {
            event["later_field"] = json!("x");
        }
        let shown = line("own_calendar", &event);
        assert!(shown.contains(&format!(", {when}; guests ")), "{shown}");
        // Beside a title the id is one of the counted fields.
        let fields = unknown + usize::from(!title.is_empty());
        check_people(&shown, "; guests ", people.len(), fields);
    }
}

/// Over many lengths and counts, a line with people fits, shows the start of
/// an address and the whole time, and counts all that it leaves out.
#[test]
fn a_line_with_people_always_shows_an_address() {
    let long = "t".repeat(200);
    // Addresses of 19 and of 60 characters.
    for (pad, total) in [(0, 1), (0, 2), (0, 12), (41, 1), (41, 2), (41, 12)] {
        let people: Vec<String> = (1..=total)
            .map(|n| format!("guest{n:02}{}@example.com", "x".repeat(pad)))
            .collect();
        for title in ["", "Sync", "Agenda for the quarterly review", &long] {
            for unknown in [0, 1] {
                for body in [0, 5, 1500] {
                    check_mails(&people, title, body, unknown);
                }
                for id in [2, 26, 200] {
                    check_events(&people, title, id, unknown);
                }
            }
        }
    }
}

/// Beside a long file id and a long search text, some of the new text shows;
/// the id is cut in the middle.
#[test]
fn a_replacement_shows_beside_a_long_id_and_search_text() {
    let file = format!("startofthisid{}endofthisfile", "0".repeat(18));
    let facts = json!({"file_id": file, "find": "f".repeat(300), "replace": "n".repeat(300)});
    let shown = line("workspace_edit.doc_replace", &facts);
    assert!(shown.contains("characters) with \"nnnnnnnnnn"), "{shown}");
    let end = " in Google Doc id startofthis\u{2026}dofthisfile";
    assert!(shown.ends_with(end), "{shown}");
}

/// A handoff names its target first; a long task is cut and counted.
#[test]
fn a_handoff_line_counts_the_rest_of_the_task() {
    let shown = handoff_line("tc", &"y".repeat(200));
    assert!(shown.starts_with("Hand off to tc: \"yyy"), "{shown}");
    assert!(shown.ends_with("y\u{2026}\" (+117 characters)"), "{shown}");
    assert_eq!(shown.chars().count(), LIMIT);
}

/// The end time is shown in the offset of the start, with its date when the
/// event ends on another day.
#[test]
fn a_time_shows_its_date_and_offset() {
    let event = json!({"action": "create", "summary": "Night run",
                       "start": "2026-10-01T23:00:00+02:00", "end": "2026-10-01T22:30:00Z"});
    let want = "Create event \"Night run\", 2026-10-01 23:00 to 2026-10-02 00:30 (+02:00); \
                guests none";
    assert_eq!(line("own_calendar", &event), want);
}

/// Facts that are missing or have another shape give no line.
#[test]
fn unreadable_facts_give_no_line() {
    let cases = [
        ("send_mail", json!({"subject": "Lunch"})),
        ("send_mail", json!({"to": [7], "subject": "Lunch"})),
        ("send_mail", json!({"to": "foo@example.com"})),
        (
            "own_calendar",
            json!({"action": "create", "summary": "S", "start": "soon", "end": "later"}),
        ),
        ("own_calendar", json!({"action": "list"})),
        ("own_tasks", json!({"task_id": "t1"})),
        (
            "save_markdown.project_file",
            json!({"root": "/work/acme", "path": "plan.md"}),
        ),
        ("workspace_edit.doc_append", json!({"text": "New line"})),
    ];
    for (kind, facts) in cases {
        let line = prompt_line(kind, &facts);
        assert!(line.is_err(), "{kind}: {line:?}");
    }
}
