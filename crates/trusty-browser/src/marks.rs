//! Whose work a tab's banner names: the agent's client and its project folder (#12983).
//!
//! Why: the user must see which agent works in a tab, and the marks must leave
//! when the tab is released, not a minute later.
//! What: `describe` on `agent.sock` stores a session's names ([`describe`]).
//! [`show`] sends them to the worker as `tab_mark` after a `select` or
//! `open_tab`; [`clear`] sends `on: false` after a `release` and at session end,
//! and the worker takes the marks away. A session that sent no `describe` (an older
//! `trusty-browser-mcp`) sends neither, and its marks end by the worker's timer.
//! Nothing waits for the worker (`peer_conn/notes.rs`): an older extension refuses
//! the op and keeps its banner without names. No name reaches a page, a reply or the audit log.
//! Test: `tests/parity_pages/marks.rs`; `names_become_one_short_harmless_line` below.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::broker::Core;
use crate::pages_ops::Session;
use crate::pairing::key_set_is;
use crate::peer_conn::Peer;
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// The `agent.sock` op that names a session's agent.
pub(crate) const DESCRIBE: &str = "describe";
/// The worker op that names, or clears, a tab's marks.
const TAB_MARK: &str = "tab_mark";
/// Longest name in characters, its ellipsis included; the banner cuts to its own width.
const LONGEST: usize = 64;

/// One session's names; `None` shows the banner's general word.
#[derive(Debug, Clone, Default)]
struct Label {
    client: Option<String>,
    project: Option<String>,
}

/// The described sessions; lives on `Core`, so no public struct gains a field.
#[derive(Default)]
pub(crate) struct State {
    labels: Mutex<HashMap<u64, Label>>,
}

impl State {
    fn labels(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Label>> {
        self.labels.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn of(&self, session: u64) -> Option<Label> {
        self.labels().get(&session).cloned()
    }

    /// The session ended; true when it had described itself.
    pub(crate) fn forget(&self, session: u64) -> bool {
        self.labels().remove(&session).is_some()
    }
}

/// Characters that draw nothing, or only a blank, or turn the text around: Unicode's
/// default-ignorable ones, the bidi controls and the blank Braille pattern.
fn unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
        | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
        | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// `raw` as one line of at most [`LONGEST`] visible characters; `None` when nothing is left.
///
/// Why: a client chooses its own name and a folder can have any name.
/// What: control characters and white space become one space, characters that
/// draw nothing are dropped, a longer name ends in an ellipsis. Markup stays: it
/// is drawn as text.
/// Test: `names_become_one_short_harmless_line`.
fn clean(raw: &str) -> Option<String> {
    let seen: String = raw
        .chars()
        .filter(|c| !unseen(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = seen.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= LONGEST {
        return (!line.is_empty()).then_some(line);
    }
    let cut: String = line.chars().take(LONGEST - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// Store the names a session gives itself: `{"op","client","project"}`, each text or null.
///
/// What: only the last component of `project` is kept, so a path never travels
/// on. Not audited: it changes nothing but the banner.
/// Test: `a_malformed_describe_is_refused_and_the_session_goes_on` in `tests/parity_pages/marks.rs`.
pub(crate) fn describe(core: &Core, session: u64, request: &Json) -> Json {
    let text = |k: &str| match request.get(k) {
        Some(Json::Null) => Some(None),
        Some(Json::Str(s)) => Some(Some(s.as_str())),
        _ => None,
    };
    let (true, Some(client), Some(project)) = (
        key_set_is(request, &["op", "client", "project"]),
        text("client"),
        text("project"),
    ) else {
        return Refusal::new("InvalidRequest").response();
    };
    let folder = |p: &str| clean(p.trim_end_matches('/').rsplit('/').next().unwrap_or(""));
    let label = Label {
        client: client.and_then(clean),
        project: project.and_then(folder),
    };
    core.marks.labels().insert(session, label);
    Json::object([("ok", Json::Bool(true))])
}

/// `label` names the tab's marks; `None` takes them away. Waits for nothing.
fn send(core: &Core, peer: &Arc<Peer>, grant: &str, tab: i64, label: Option<Label>) {
    let on = label.is_some();
    let label = label.unwrap_or_default();
    let name = |v: Option<String>| v.map_or(Json::Null, Json::from);
    let args = vec![
        ("client", name(label.client)),
        ("project", name(label.project)),
        ("on", Json::Bool(on)),
    ];
    peer.note(&*core.entropy, TAB_MARK, grant, tab, args);
}

/// Name `session`'s agent in the banner of `tab`, which it has just leased.
///
/// Test: `a_described_session_names_its_tabs_and_clears_them`,
/// `a_silent_worker_holds_no_op_for_a_name` in `tests/parity_pages/marks.rs`.
pub(crate) fn show(core: &Core, session: &Session, peer: &Arc<Peer>, tab: i64) {
    if let Some(label) = core.marks.of(session.id) {
        send(core, peer, &session.grant, tab, Some(label));
    }
}

/// Take the marks off `tab`, whose lease a described session under `grant` just lost.
///
/// What: sends nothing when some session holds the tab by now: the marks are its
/// own. The note is queued under the lease table's lock, so the next holder's
/// names always come after it.
/// Test: `a_described_session_names_its_tabs_and_clears_them`,
/// `a_late_clear_spares_the_next_holder` in `tests/parity_pages/marks.rs`.
pub(crate) fn clear(core: &Core, grant: &str, peer: &Arc<Peer>, tab: i64) {
    let now = core.lease_clock.now();
    let mut leases = core.lock();
    if leases.active(&peer.generation, tab, now).is_none() {
        send(core, peer, grant, tab, None);
    }
}

/// [`clear`] after a `release`, when the session described itself.
pub(crate) fn released(core: &Core, session: &Session, peer: &Arc<Peer>, tab: i64) {
    if core.marks.of(session.id).is_some() {
        clear(core, &session.grant, peer, tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_one_short_harmless_line() {
        let long = "x".repeat(65);
        let cut = format!("{}…", "x".repeat(63));
        let fits = "é".repeat(64);
        for (raw, want) in [
            ("claude-code", Some("claude-code")),
            (" a\u{0}b\r\n\tc\u{85}d\u{7f} ", Some("a b c d")),
            ("\u{202e}gnp.exe\u{2066}\u{200f}\u{61c}", Some("gnp.exe")),
            ("a\u{200b}\u{feff}\u{e0041}b", Some("ab")),
            (
                "\u{34f}\u{115f}\u{1160}\u{17b4}\u{180b}\u{2800}\u{3164}\u{ffa0}\u{1d173}",
                None,
            ),
            ("\u{2800}shop\u{fe0f}\u{e0100}", Some("shop")),
            (
                "<img src=x onerror=alert(1)>",
                Some("<img src=x onerror=alert(1)>"),
            ),
            ("עברית", Some("עברית")),
            (long.as_str(), Some(cut.as_str())),
            (fits.as_str(), Some(fits.as_str())),
            ("", None),
            (" \u{202e}\n", None),
        ] {
            assert_eq!(clean(raw).as_deref(), want, "{raw:?}");
        }
    }
}
