//! The replies that the hook of Codex refused at the delivery (#14516).
//!
//! Why: `queued` says only that the Codex queue took a message. The hook
//! (`codex_hook/pin_hook.py`) can still refuse it when Codex takes it, and then
//! the thread that asked never gets the reply. The hook writes each decision to
//! `pin-hook.log` in its folder; that log is how the sender learns of it.
//! What: a claim names the hook folder it was sent under (`hook`). For a claim in
//! state `queued`, [`Logs::refusal`] reads that folder's log: a `REFUSE` row for the
//! claim's event and thread, written at or after the claim (`last`), with no
//! `ALLOW` row beside it, is a refusal. [`settle`] marks such claims `refused`; it
//! runs under the lock of [`super::wake`]. [`refused_lines`] is the Architect's
//! hook block of every refused reply, read only. A log that cannot be read is an
//! error, never "nothing refused"; a log that does not exist holds no decision.
//! A hook that ends without a row (no python, a crash, the 8 s wait, a failed
//! write) refuses too, so a queued claim with no decision [`DEADLINE_SECS`] after
//! it is listed as unanswered; its state stays. A malformed line is skipped,
//! counted and shown in the same block; it stops no send.
//! Test: `a_reply_the_hook_refuses_at_delivery_is_listed_and_can_be_sent_again`,
//! `a_claim_the_hook_never_decided_is_listed_after_its_deadline`,
//! `a_malformed_hook_log_line_is_skipped_counted_and_shown`, the unit tests below.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::Path;

use super::claims::load_outbox;
use crate::inbox::cursor::Inbox;
use crate::profiles::odict::{as_str, pairs, set, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::get;

/// The file the hook writes its decisions to, in its folder.
const LOG: &str = "pin-hook.log";
/// The state of a claim that the hook refused.
pub(super) const REFUSED: &str = "refused";
/// #14516: how long after a claim's `last` the hook's decision must be on record.
/// `last` is taken before the second pin question (at most 10 s, and 1 s to end),
/// the queue call takes at most 20 s, Codex takes the message up to 10 s later
/// ([`super::hook`]) and gives the hook at most its 20 s limit (the guard's own
/// two 8 s reads end sooner): 61 s. Twice that, rounded, leaves room for a slow host.
pub(super) const DEADLINE_SECS: u32 = 120;

/// One decision of the hook, as `pin_hook.py` writes it.
struct Decision {
    at: f64,
    allow: bool,
    why: String,
    chat: Option<String>,
    event: Option<String>,
}

/// A time in seconds, written as a float or an integer.
fn seconds(v: Option<&PyValue>) -> Option<f64> {
    match v {
        Some(PyValue::Float(f)) => Some(*f),
        Some(PyValue::Int(PyInt::Small(n))) => Some(*n as f64),
        _ => None,
    }
}

/// One line of the log; `None` when it is not a decision in the hook's form.
fn decision(line: &str) -> Option<Decision> {
    let row = loads(line).ok().filter(|r| matches!(r, PyValue::Dict(_)))?;
    let allow = match as_str(get(&row, "verdict"))? {
        "ALLOW" => true,
        "REFUSE" => false,
        _ => return None,
    };
    let owned = |key: &str| as_str(get(&row, key)).map(str::to_owned);
    Some(Decision {
        at: seconds(get(&row, "t"))?,
        allow,
        why: owned("why").unwrap_or_default(),
        chat: owned("chat"),
        event: owned("event"),
    })
}

/// The log of one folder: its decisions, and the numbers of the lines skipped.
#[derive(Default)]
struct Log {
    rows: Vec<Decision>,
    malformed: Vec<usize>,
}

/// The log of `folder`; empty when the file does not exist.
fn decisions(folder: &str) -> Result<Log, String> {
    let path = Path::new(folder).join(LOG);
    let raw = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Log::default()),
        Err(e) => {
            return Err(format!(
                "{} cannot be read: {e}; a refused reply may be shown as queued; repair it, then run this again",
                path.display()
            ));
        }
    };
    let mut log = Log::default();
    // #14516: a bad line, also one with bytes that are not UTF-8, is skipped and counted.
    for (n, line) in String::from_utf8_lossy(&raw).lines().enumerate() {
        match decision(line) {
            Some(d) => log.rows.push(d),
            None => log.malformed.push(n + 1),
        }
    }
    Ok(log)
}

/// What the log says about one queued claim.
enum Seen {
    /// Refused, for this reason, and never let pass.
    Refused(String),
    /// Let pass at least once: it may have arrived.
    Allowed,
    /// No decision at or after `last`, the time of the claim.
    Nothing { last: f64 },
}

/// The logs of one run, each read once.
#[derive(Default)]
pub(super) struct Logs(HashMap<String, Log>);

impl Logs {
    /// What the log of the claim's hook folder says about the claim `row` of
    /// `event`; `None` when `row` is not a queued claim of this program.
    fn seen(&mut self, event: &str, row: &PyValue) -> Result<Option<Seen>, String> {
        let (Some("queued"), Some(folder), Some(thread), Some(last)) = (
            as_str(get(row, "state")),
            as_str(get(row, "hook")),
            as_str(get(row, "thread")),
            seconds(get(row, "last")),
        ) else {
            return Ok(None);
        };
        let log = match self.0.entry(folder.to_owned()) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(decisions(folder)?),
        };
        let mut seen = Seen::Nothing { last };
        let ours = log.rows.iter().filter(|d| {
            d.event.as_deref() == Some(event) && d.chat.as_deref() == Some(thread) && d.at >= last
        });
        for d in ours {
            // A pass means the message may have arrived: it is never sent again.
            if d.allow {
                return Ok(Some(Seen::Allowed));
            }
            seen = Seen::Refused(d.why.clone());
        }
        Ok(Some(seen))
    }

    /// Why: the one rule that says a queued message never reached its thread.
    /// What: the hook's reason when it refused the claim `row` of `event`; `None`
    /// when it did not, or let it pass, or `row` is not a queued claim of this
    /// program. `Err` is a log that cannot be read.
    /// Test: `only_a_refusal_after_the_claim_and_without_a_pass_counts`.
    pub(super) fn refusal(&mut self, event: &str, row: &PyValue) -> Result<Option<String>, String> {
        Ok(match self.seen(event, row)? {
            Some(Seen::Refused(why)) => Some(why),
            _ => None,
        })
    }

    /// #14516: one line per log read that had malformed lines, sorted by folder.
    fn skipped(&self) -> Vec<String> {
        let mut bad: Vec<_> = self
            .0
            .iter()
            .filter(|(_, l)| !l.malformed.is_empty())
            .collect();
        bad.sort_unstable_by_key(|(folder, _)| *folder);
        let line = |(folder, log): (&String, &Log)| {
            let n = log.malformed.len();
            let s = if n == 1 { "" } else { "s" };
            let first: Vec<_> = log.malformed.iter().take(5).map(usize::to_string).collect();
            let more = if n > 5 { ", ..." } else { "" };
            format!(
                "REFUSED REPLIES: {} has {n} malformed line{s} ({}{more}), skipped; a refusal written there is not seen, so its reply shows as unanswered after {DEADLINE_SECS} s",
                Path::new(folder).join(LOG).display(),
                first.join(", ")
            )
        };
        bad.into_iter().map(line).collect()
    }
}

/// Why: a refused message must not stay `queued`, as it never reached the thread.
/// What: marks each claim of `outbox` that the hook refused `refused`, the hook's
/// reason in `why`; `Ok(true)` when one changed. The caller holds the lock and
/// saves the outbox.
/// Test: `a_reply_the_hook_refuses_at_delivery_is_listed_and_can_be_sent_again`.
pub(super) fn settle(outbox: &mut PyValue) -> Result<bool, String> {
    let mut logs = Logs::default();
    let mut found = Vec::new();
    for (event, row) in pairs(outbox).unwrap_or_default() {
        if let Some(why) = logs.refusal(event, row)? {
            found.push((event.clone(), row.clone(), why));
        }
    }
    for (event, mut row, why) in found.iter().cloned() {
        set(&mut row, "state", text(REFUSED));
        set(
            &mut row,
            "why",
            text(&format!("the hook refused it at delivery: {why}")),
        );
        set(outbox, &event, row);
    }
    Ok(!found.is_empty())
}

/// Why: a refused reply is an unanswered request; the Architect must see it on
/// every turn, also before the next `reply` marks the claim.
/// What: the hook block's lines at `now`, one per claim that is `refused`, that
/// the hook refused, or that is queued with no decision of the hook
/// [`DEADLINE_SECS`] after it, under one heading; then one line per log with
/// malformed lines. None when there is none. A file that cannot be read is a line too.
/// Test: `a_reply_the_hook_refuses_at_delivery_is_listed_and_can_be_sent_again`,
/// `a_claim_the_hook_never_decided_is_listed_after_its_deadline`,
/// `a_malformed_hook_log_line_is_skipped_counted_and_shown`.
pub(crate) fn refused_lines(inbox: &Inbox, now: f64) -> Vec<String> {
    let not_known = |why: String| vec![format!("REFUSED REPLIES: not known, {why}")];
    let outbox = match load_outbox(inbox) {
        Ok(o) => o,
        Err(why) => return not_known(why),
    };
    let mut logs = Logs::default();
    let mut lines = Vec::new();
    for (event, row) in pairs(&outbox).unwrap_or_default() {
        let why = match as_str(get(row, "state")) {
            Some(REFUSED) => as_str(get(row, "why")).unwrap_or("refused").to_owned(),
            _ => match logs.seen(event, row) {
                Ok(Some(Seen::Refused(why))) => format!("the hook refused it at delivery: {why}"),
                // #14516: a hook that ends without a row refuses with no record.
                Ok(Some(Seen::Nothing { last })) if now - last > f64::from(DEADLINE_SECS) => {
                    format!(
                        "unanswered, the hook of Codex wrote no decision on it within {DEADLINE_SECS} s of the claim, so it may have refused it without a record; it can still arrive when the thread is opened, so it stays queued and is not sent again by itself"
                    )
                }
                Ok(_) => continue,
                Err(why) => return not_known(why),
            },
        };
        let thread = as_str(get(row, "thread")).unwrap_or("an unknown thread");
        lines.push(format!("{event} to {thread}: {why}"));
    }
    if !lines.is_empty() {
        lines.insert(0, "REFUSED REPLIES (the hook of Codex refused them at delivery or left no decision on them, so the thread that asked may have no answer; send a refused one again with: trusty-architect-mcp reply <id> \"<the same text>\" --send-held)".to_owned());
    }
    // #14516: a malformed line is skipped, but shown.
    lines.extend(logs.skipped());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::odict::dict;

    #[test]
    fn only_a_refusal_after_the_claim_and_without_a_pass_counts() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().display().to_string();
        let row = |verdict: &str, t: f64, chat: &str, event: &str| {
            format!(
                "{{\"t\": {t}, \"verdict\": \"{verdict}\", \"why\": \"w{t}\", \"chat\": \"{chat}\", \"event\": \"{event}\"}}\n"
            )
        };
        let claim = |state: &str| {
            dict(vec![
                ("state", text(state)),
                ("hook", text(&folder)),
                ("thread", text("a")),
                ("last", PyValue::Float(10.0)),
            ])
        };
        let ask = |log: &str, state: &str| {
            std::fs::write(dir.path().join(LOG), log).unwrap();
            Logs::default().refusal("e-1", &claim(state))
        };
        let before = row("REFUSE", 9.0, "a", "e-1");
        let after = row("REFUSE", 11.0, "a", "e-1");
        assert_eq!(ask(&after, "queued"), Ok(Some("w11".to_owned())));
        assert_eq!(ask(&before, "queued"), Ok(None));
        assert_eq!(ask(&row("REFUSE", 11.0, "b", "e-1"), "queued"), Ok(None));
        assert_eq!(ask(&row("REFUSE", 11.0, "a", "e-2"), "queued"), Ok(None));
        let passed = format!("{after}{}", row("ALLOW", 12.0, "a", "e-1"));
        assert_eq!(ask(&passed, "queued"), Ok(None));
        assert_eq!(ask(&after, "unknown"), Ok(None));
        // #14516: a malformed line is skipped and counted, never an error.
        let cut = format!("{after}{{\"t\": 12");
        std::fs::write(dir.path().join(LOG), cut).unwrap();
        let mut logs = Logs::default();
        assert_eq!(
            logs.refusal("e-1", &claim("queued")),
            Ok(Some("w11".to_owned()))
        );
        let skipped = logs.skipped();
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert!(
            skipped[0].contains("1 malformed line (2), skipped"),
            "{skipped:?}"
        );
        std::fs::remove_file(dir.path().join(LOG)).unwrap();
        assert_eq!(Logs::default().refusal("e-1", &claim("queued")), Ok(None));
    }
}
