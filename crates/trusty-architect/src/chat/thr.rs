//! `chat_thr.py`: free chat threads (`THR-xxxx`), their names, and the
//! sidebar type and group of any thread id.
//!
//! Why: a "New thread" opens a chat tied to no IL or dashboard item, shown in
//! a clean pane and re-nameable; the sidebar filters threads by IL object.
//! What: [`create`] appends an `open` record `{thread, target, name, free}`,
//! [`rename`] a `name` record; [`names`] folds them to each thread's current
//! name; [`clean_name`], [`kind_of`], [`group_of`], [`is_thr`], [`new_id`].
//! The caller checks write authorization and the target session.
//! Test: `chat_thr_matches_python`.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::rx::{chars, id36, lower_alnum};
use super::store::{ChatEnv, Rec, RecVal, append, base, dollar, is_target, messages};
use super::{ChatError, clen, get_str, invalid, is_cf, py_str, truthy};
use crate::ids36::DIGITS;
use crate::pystr::is_space;

/// The free-thread id prefix.
pub const PREFIX: &str = "THR-";
/// Characters of a thread name, at most.
pub const MAX_NAME: usize = 80;
/// The sidebar's filter chips.
pub const KINDS: [&str; 6] = ["G", "D", "A", "T", "Q", "B"];
/// The Main thread's id.
pub const MAIN: &str = "main";

/// `THR_RE`: `^THR-[0-9a-km-np-z]{4}$`.
pub fn is_thr(tid: &str) -> bool {
    dollar(tid, |c| {
        c.len() == 8 && c[..4] == ['T', 'H', 'R', '-'] && c[4..].iter().all(|x| id36(*x))
    })
}

/// `_KIND_ID`: `^(?:a[ir]-)?([GPADTSQB])[0-9a-z]{2}$` -> the letter.
fn kind_letter(tid: &str) -> Option<char> {
    let body = |b: &[char]| {
        (b.len() == 3 && "GPADTSQB".contains(b[0]) && lower_alnum(b[1]) && lower_alnum(b[2]))
            .then_some(b[0])
    };
    let one = |c: &[char]| {
        let pre = c.len() > 3 && c[0] == 'a' && (c[1] == 'i' || c[1] == 'r') && c[2] == '-';
        pre.then(|| body(&c[3..])).flatten().or_else(|| body(c))
    };
    let c = chars(tid);
    one(&c).or_else(|| {
        (c.last() == Some(&'\n'))
            .then(|| one(&c[..c.len() - 1]))
            .flatten()
    })
}

/// `^M?B[0-9a-f]{4}$`.
fn is_brief(tid: &str) -> bool {
    dollar(tid, |c| {
        let b = if c.first() == Some(&'M') { &c[1..] } else { c };
        b.len() == 5
            && b[0] == 'B'
            && b[1..]
                .iter()
                .all(|x| x.is_ascii_digit() || ('a'..='f').contains(x))
    })
}

/// The sidebar filter type: `main`, `THR`, one of [`KINDS`], or `other`.
pub fn kind_of(tid: &str) -> String {
    if tid == MAIN {
        return "main".to_owned();
    }
    if is_thr(tid) {
        return "THR".to_owned();
    }
    if let Some(k) = kind_letter(tid) {
        let k = k.to_string();
        return if KINDS.contains(&k.as_str()) {
            k
        } else {
            "other".to_owned()
        };
    }
    (if is_brief(tid) { "B" } else { "other" }).to_owned()
}

/// The thread-list group: main, decision, task, goal, thread or other.
pub fn group_of(tid: &str) -> &'static str {
    if tid == MAIN {
        return "main";
    }
    if is_thr(tid) {
        return "thread";
    }
    match kind_letter(tid) {
        Some('D') => "decision",
        Some('T') => "task",
        Some('G') => "goal",
        _ => "other",
    }
}

/// A `THR-` id not in `taken` (up to 100 draws).
///
/// # Errors
/// The random source failed, or 100 draws all clashed.
pub fn new_id(taken: &[String], env: &dyn ChatEnv) -> Result<String, ChatError> {
    let digits: Vec<char> = DIGITS.chars().collect();
    let limit = (256 / digits.len() * digits.len()) as u8;
    for _ in 0..100 {
        let mut tid = PREFIX.to_owned();
        while clen(&tid) < 8 {
            let mut b = [0u8; 1];
            env.fill(&mut b)?;
            if b[0] < limit {
                tid.push(digits[usize::from(b[0]) % digits.len()]);
            }
        }
        if !taken.contains(&tid) {
            return Ok(tid);
        }
    }
    Err(invalid("no free THR id"))
}

/// The stored form of a name: line breaks to spaces, other control and
/// format characters dropped (the emoji joiner kept), whitespace folded.
///
/// # Errors
/// Not a string, empty, or over [`MAX_NAME`] characters.
pub fn clean_name(name: &Value) -> Result<String, ChatError> {
    let Some(name) = name.as_str() else {
        return Err(invalid("name must be text"));
    };
    let s: String = name
        .chars()
        .map(|c| {
            if "\t\n\r\u{b}\u{c}\u{85}\u{2028}\u{2029}".contains(c) {
                ' '
            } else {
                c
            }
        })
        .filter(|c| !(c.is_control() || is_cf(*c)) || *c == '\u{200d}')
        .collect();
    let mut out = String::new();
    let mut gap = false;
    for c in chars(&s) {
        if is_space(c) {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        out.push(c);
    }
    if out.is_empty() {
        return Err(invalid("name is empty"));
    }
    if clen(&out) > MAX_NAME {
        return Err(invalid(format!("name over {MAX_NAME} characters")));
    }
    Ok(out)
}

/// `New thread HH:MMZ`.
pub fn default_name(now: DateTime<Utc>) -> String {
    format!("New thread {}", now.format("%H:%MZ"))
}

/// Opens a free thread into `target`; `taken` lists the thread ids in use.
///
/// # Errors
/// A bad target; i/o failures.
pub fn create(
    d: &Path,
    target: &str,
    taken: &[String],
    env: &dyn ChatEnv,
) -> Result<Rec, ChatError> {
    if !is_target(target) {
        return Err(invalid("target must be a tmux session name"));
    }
    let tid = new_id(taken, env)?;
    let mut rec = base(env, "open", &tid)?;
    rec.0
        .push(("target", RecVal::V(Value::String(target.to_owned()))));
    rec.0
        .push(("name", RecVal::V(Value::String(default_name(env.now())))));
    rec.0.push(("free", RecVal::V(Value::Bool(true))));
    append(&messages(d), &rec)?;
    Ok(rec)
}

/// `{THR id: name}` in first-open order: the open record's name, replaced by
/// each later `name` record of the thread.
pub fn names(records: &[Value]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for m in records {
        let Some(t) = get_str(m, "thread").filter(|t| is_thr(t)) else {
            continue;
        };
        let pos = out.iter().position(|(k, _)| k == t);
        match (get_str(m, "kind"), pos) {
            (Some("open"), None) if truthy(m.get("free")) => {
                let name = if truthy(m.get("name")) {
                    m.get("name").map(py_str).unwrap_or_default()
                } else {
                    t.to_owned()
                };
                out.push((t.to_owned(), name));
            }
            (Some("name"), Some(i)) => {
                if let Some(n) = get_str(m, "name") {
                    out[i].1 = n.to_owned();
                }
            }
            _ => {}
        }
    }
    out
}

/// Records a new name for an existing THR thread.
///
/// # Errors
/// Any other id, a THR id with no open record, or a bad name.
pub fn rename(
    d: &Path,
    tid: &str,
    name: &Value,
    records: &[Value],
    by: &str,
    env: &dyn ChatEnv,
) -> Result<Rec, ChatError> {
    if !is_thr(tid) || !names(records).iter().any(|(k, _)| k == tid) {
        return Err(invalid(
            "only a THR thread made with New thread can be renamed",
        ));
    }
    let clean = clean_name(name)?;
    let mut rec = base(env, "name", tid)?;
    rec.0.push(("name", RecVal::V(Value::String(clean))));
    rec.0.push(("by", RecVal::V(Value::String(by.to_owned()))));
    append(&messages(d), &rec)?;
    Ok(rec)
}
