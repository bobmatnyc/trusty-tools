//! The presence dialog's line for a write to the assistant's own calendar.
//!
//! Why: the owner knows an event by its title and time, not by its id.
//! What: [`calendar_line`] names the title, the time and the guests. For a
//! delete or a change, code read the present title and time when
//! the action was proposed ([`NamedItem`]); the line says when there are none,
//! and says when the action is on a whole series.
//! Test: `crate::ask::tests::approval_item_tests` — the whole module;
//! `crate::ask::tests::approval_prompt_tests`.

use serde_json::Value;

use super::wording::{fit, is_cut, span, width};
use super::{
    FIELD, Item, LIMIT, Line, MIN_CUT, SHORT_ID, around, more, no_title, people, share, text,
    unshown,
};
use crate::ask::calendar::{self, CalendarRequest};
use crate::ask::tools::approved_write::named_item::{EventKind, NamedItem};

/// One form of an event's line: `lead`, `name`, `when`, the guests, `rest`.
struct Form<'a> {
    lead: &'a str,
    name: Option<&'a str>,
    when: &'a str,
    rest: String,
}

/// The first of `forms`, or a later one that keeps the limit or shows more
/// of the guests or the title. The name keeps `kept` characters, or fewer
/// when no character of a guest would show. A cut time is only better than
/// no character of a guest.
/// Test: `crate::ask::tests::approval_item_tests::a_line_with_a_read_title_fits_and_shows_a_guest`.
fn event_line(guests: &[Item], kept: usize, forms: &[Form<'_>]) -> Line {
    let lines = forms.iter().map(|form| {
        let middle = format!("{}; guests ", form.when);
        let taken = width(form.lead) + width(&middle) + width(&form.rest);
        let room = LIMIT.saturating_sub(taken);
        let [names, name] = share(guests, "guest", form.name, kept, room);
        let line = format!("{}{name}{middle}{names}{}", form.lead, form.rest);
        let none = usize::from(names.starts_with('\u{2026}'));
        let cut = is_cut(&names).then(|| LIMIT.saturating_sub(width(&names)));
        let hidden = LIMIT * (2 * none + usize::from(is_cut(form.when))) + cut.unwrap_or(0);
        // A short id is no loss; a cut title is one.
        let cut_title = kept > SHORT_ID && is_cut(&name);
        ((width(&line) > LIMIT, hidden, cut_title), names, line)
    });
    let best = lines.min_by_key(|(cost, _, _)| *cost);
    let (_, names, line) = best.ok_or("its facts could not be read")?;
    if names.starts_with('\u{2026}') && kept > SHORT_ID {
        return event_line(guests, SHORT_ID, forms);
    }
    Ok(line)
}

/// `guests`, or the one word `none` when there are none.
fn guests_or(mut guests: Vec<Item>, none: &str) -> Vec<Item> {
    if guests.is_empty() {
        guests.push((String::new(), none.to_string()));
    }
    guests
}

/// The time of the event read as `item`.
fn time_of(item: &NamedItem) -> Line {
    let at = |time: &Option<String>| time.clone().ok_or("its time could not be read");
    span(&at(&item.start)?, &at(&item.end)?)
}

/// The start of the series read as `item`: its date and clock time, or its
/// date alone for whole days.
/// Test: `crate::ask::tests::approval_item_tests::a_series_is_named_as_the_whole_series`.
pub(crate) fn series_start(item: &NamedItem) -> Line {
    let time = time_of(item)?;
    let time = time.strip_prefix("all day from ").unwrap_or(&time);
    Ok(start_of(time).to_string())
}

/// The start of `time`, a [`span`].
fn start_of(time: &str) -> &str {
    let start = time.split(" until ").next().unwrap_or(time);
    start.split(" to ").next().unwrap_or(start)
}

/// What the action on `item` is on. These words never give way.
fn target(item: &NamedItem) -> &'static str {
    match item.kind {
        Some(EventKind::Series) => "the whole series",
        // [`one_date`] says more when there is room.
        Some(EventKind::Single | EventKind::OneDate) => "event",
        None => "event or series",
    }
}

/// `line` of `verb` with "one date of the series" for "event", when `item` is
/// one date and the longer line fits.
/// Test: `crate::ask::tests::approval_item_tests::one_date_of_a_series_is_named_when_there_is_room`.
fn one_date(line: String, verb: &str, item: &NamedItem) -> String {
    if item.kind != Some(EventKind::OneDate) {
        return line;
    }
    let long = line
        .strip_prefix(&format!("{verb} event "))
        .map(|rest| format!("{verb} one date of the series {rest}"));
    long.filter(|long| width(long) <= LIMIT).unwrap_or(line)
}

/// The line of an `own_calendar` write: title, time, guests, and a count of
/// the other fields it sets. An event named only by its id shows what was
/// read as `item`, or says why no title shows. The note that none is recorded
/// gives way to a guest; the note that the read failed only gets shorter.
/// Test: `crate::ask::tests::approval_prompt_tests::a_changed_event_shows_its_guest`,
/// `crate::ask::tests::approval_prompt_tests::a_write_that_gives_no_title_says_so`.
pub(super) fn calendar_line(args: &Value, item: Option<&NamedItem>) -> Line {
    let (id, fields) = match calendar::parse_request(args)? {
        CalendarRequest::Create { fields } => (None, fields),
        CalendarRequest::Update { event_id, fields } => (Some(event_id), fields),
        CalendarRequest::Delete { event_id } => return delete_line(args, &event_id, item),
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
    let unset = id.as_ref().map_or("none", |_| "unchanged");
    let guests = guests_or(people(&fields, "attendees")?, unset);
    // An event id counts here unless the line shows it.
    let left = unshown(args, &["summary", "start", "end", "attendees"]);
    let lead = match (&id, title) {
        (None, _) => "Create event ",
        (Some(id), new) if new.is_none() || item.is_some() => {
            let left = left.saturating_sub(1);
            return changed_line(id, item, new, moved.as_deref(), &guests, left);
        }
        (Some(_), _) => "Change event to ",
    };
    let when = format!(", {}", moved.as_deref().unwrap_or("time unchanged"));
    let form = Form {
        lead,
        name: Some(title.ok_or("its title could not be read")?),
        when: &when,
        rest: more(left),
    };
    event_line(&guests, MIN_CUT, &[form])
}

/// The line that deletes the event `id`: the title, time and guests read as
/// `item`; its id only when there is no title.
/// Test: `crate::ask::tests::approval_item_tests::a_deletion_shows_what_was_read`,
/// `crate::ask::tests::approval_item_tests::a_series_is_named_as_the_whole_series`.
fn delete_line(args: &Value, id: &str, item: Option<&NamedItem>) -> Line {
    let rest = more(unshown(args, &["event_id"]));
    let Some(read) = item.filter(|item| !item.failed) else {
        let (what, why) = item.map_or(("calendar event", "are not recorded"), |item| {
            (target(item), "could not be read")
        });
        let tail = format!(" (its title, time and guests {why}){rest}");
        return Ok(around(&format!("Delete {what} id "), id, &tail));
    };
    let guests = read.guests.iter().map(|who| (String::new(), who.clone()));
    let guests = guests_or(guests.collect(), "none");
    let when = match read.kind {
        Some(EventKind::Series) => format!(", since {}", series_start(read)?),
        _ => format!(", {}", time_of(read)?),
    };
    let (mark, name, kept, notes) = match read.title.as_deref() {
        Some(title) => ("", title, MIN_CUT, vec![""]),
        None => ("id ", id, SHORT_ID, vec![no_title(item), ""]),
    };
    let lead = format!("Delete {} {mark}", target(read));
    let mut forms = Vec::new();
    for note in notes {
        forms.push(Form {
            lead: &lead,
            name: Some(name),
            when: &when,
            rest: format!("{rest}{note}"),
        });
    }
    let line = event_line(&guests, kept, &forms)?;
    Ok(one_date(line, "Delete", read))
}

/// The line that gives the event read as `item` the title `new`. With no room
/// the present title gives way first, and is counted. The start of a series
/// that keeps its time shows only when there is room left.
/// Test: `crate::ask::tests::approval_item_tests::a_new_title_shows_beside_the_present_one`.
fn retitled_line(new: &str, item: &NamedItem, guests: &[Item], whens: &[(String, usize)]) -> Line {
    let what = target(item);
    let from = |old: &str| format!("Change {what} {old} to ");
    let title = item.title.as_deref();
    let old = |max| from(&title.map_or("(no title)".into(), |old| fit(old, max, true)));
    let leads = if item.failed {
        let unread = ["its title could not be read", "title unread"];
        unread.map(|why| (from(&format!("({why})")), 1)).to_vec()
    } else {
        vec![(old(SHORT_ID), 0usize), (format!("Change {what} to "), 1)]
    };
    let forms = leads.iter().flat_map(|(lead, gone)| {
        whens.iter().map(move |(when, left)| Form {
            lead,
            name: Some(new),
            when,
            rest: more(left + gone),
        })
    });
    let mut line = event_line(guests, MIN_CUT, &forms.collect::<Vec<_>>())?;
    let mut lengthen = |short: &str, long: &str| {
        let long = line.replacen(short, long, 1);
        if width(&long) <= LIMIT {
            line = long;
        }
    };
    lengthen(&old(SHORT_ID), &old(FIELD));
    if item.kind == Some(EventKind::Series) {
        // No shown title holds a quote, so this is the end of the new one.
        let since = format!("\", time unchanged, since {}; ", series_start(item)?);
        lengthen("\", time unchanged; ", &since);
    }
    Ok(one_date(line, "Change", item))
}

/// The line that changes the event `id`: the `new` title if any, the title and
/// present time read as `item`, the time it is `moved` to, and the `left`
/// other fields. A present time with no room is one of these. After a new
/// title or a failed read, words say if the time is a new one.
/// Test: `crate::ask::tests::approval_item_tests::an_untitled_change_shows_the_present_title_and_time`,
/// `crate::ask::tests::approval_item_tests::a_series_is_named_as_the_whole_series`.
fn changed_line(
    id: &str,
    item: Option<&NamedItem>,
    new: Option<&str>,
    moved: Option<&str>,
    guests: &[Item],
    left: usize,
) -> Line {
    let read = item.filter(|item| !item.failed);
    let series = read.is_some_and(|read| read.kind == Some(EventKind::Series));
    let time_read = if series { series_start } else { time_of };
    let was = read.map(time_read).transpose()?;
    let whens = match (moved, was) {
        (None, Some(was)) if new.is_none() => {
            let of = if series { ", since" } else { " of" };
            vec![(format!("{of} {was}"), left)]
        }
        (None, _) => vec![(", time unchanged".to_string(), left)],
        (Some(time), None) if item.is_none() => vec![(format!(", {time}"), left)],
        (Some(time), was) => {
            let worded = new.is_some() || was.is_none();
            let to = if worded { ", moved to" } else { " to" };
            let (mut whens, mut left) = (Vec::new(), left);
            if let Some(was) = was {
                let was = was.split(" to ").next().unwrap_or_default();
                whens.push((format!("{to} {time}, was {was}"), left));
                left += 1;
            }
            whens.push((format!("{to} {time}"), left));
            if worded {
                whens.push((format!("{to} {}\u{2026}", start_of(time)), left));
            }
            whens
        }
    };
    if let (Some(new), Some(item)) = (new, item) {
        return retitled_line(new, item, guests, &whens);
    }
    let title = item.and_then(|item| item.title.as_deref());
    let failed = item.is_some_and(|item| item.failed);
    let (mark, name, kept, notes) = match title {
        Some(title) => ("", title, MIN_CUT, vec![""]),
        None if failed => {
            let notes = vec![no_title(item), "; title unreadable"];
            ("id ", id, SHORT_ID, notes)
        }
        None => ("id ", id, SHORT_ID, vec![no_title(item), ""]),
    };
    let what = item.map_or("event", target);
    let (lead, bare) = (format!("Change {what} {mark}"), format!("Change {what}"));
    // The id gives way to the guests; counted.
    let nameless = title.is_none() && what != "event";
    let last = notes.last().copied().unwrap_or_default();
    let mut forms = Vec::new();
    for (when, left) in &whens {
        for note in &notes {
            forms.push(Form {
                lead: &lead,
                name: Some(name),
                when,
                rest: format!("{}{note}", more(*left)),
            });
        }
        if nameless {
            forms.push(Form {
                lead: &bare,
                name: None,
                when,
                rest: format!("{}{last}", more(left + 1)),
            });
        }
    }
    let line = event_line(guests, kept, &forms)?;
    Ok(match read {
        Some(read) => one_date(line, "Change", read),
        None => line,
    })
}
