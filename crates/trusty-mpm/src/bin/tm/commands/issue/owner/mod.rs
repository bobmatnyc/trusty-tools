//! `tm issue owner <N>`: who owns an issue, read-only (#8250).
//!
//! Why: two sessions on two machines worked on one issue. The rule is the
//! "Issue ownership" section of `content/skills/tm-ticketing.md`; this module
//! decides it from GitHub and git, and two verbs stop on the answer.
//! What: [`check`] reads everything (`reads`, `work`), walks the comments
//! (`ledger`, `lines`) and answers free, mine, owned or unclear ([`Answer`]).
//! A read that fails, is cut off or does not parse answers unclear. The stops
//! are [`claim::transition`] (`tm issue transition <N> <in progress>`) and
//! `commands::pr::owner_stop` (`tm pr open`).
//! Test: `tests.rs`.

pub(crate) mod claim;
mod ledger;
mod lines;
mod reads;
mod work;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

use std::path::Path;

use trusty_mpm::session_manager::worktree_maker::{WorktreeMaker, worktree_maker};

use crate::commands::ticket::runner::CommandRunner;
pub(crate) use ledger::Holder;
use ledger::{Ledger, same};
use reads::{Facts, Maker};

/// Printed with every answer: what the command cannot prove.
const CAUTION: &str = "a shared login does not prove who wrote a comment; an owner ruling has \
                       no fixed line and is not read";

/// The four answers, each with its own exit code.
///
/// Why: 1 and 2 are the codes of a failed command and a usage error, so no
/// answer uses them, and only `free` is 0.
/// Test: `owner_each_answer_has_its_own_exit_code_8250`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Nobody owns the issue: claim it, then start.
    Free,
    /// This session owns it.
    Mine,
    /// Another person or session owns it.
    Owned,
    /// It cannot be decided.
    Unclear,
}

impl Answer {
    /// The process exit code.
    pub(crate) fn exit_code(self) -> i32 {
        match self {
            Self::Free => 0,
            Self::Mine => 10,
            Self::Owned => 11,
            Self::Unclear => 12,
        }
    }

    /// The word printed for people and machines.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Mine => "mine",
            Self::Owned => "owned",
            Self::Unclear => "unclear",
        }
    }
}

/// The calling session.
#[derive(Debug, Clone, Default)]
pub(crate) struct Me {
    /// The 8-character short id; `None` when the process belongs to no session.
    pub(crate) id: Option<String>,
    /// Session name.
    pub(crate) name: Option<String>,
    /// Every full session id of this process, to match worktree markers.
    pub(crate) sessions: Vec<String>,
}

impl Me {
    /// Read the calling session from the environment.
    ///
    /// What: the id is `$TM_MANAGED_SESSION_ID`, else `$CLAUDE_CODE_SESSION_ID`,
    /// the order the rule gives. A dispatched agent inherits both.
    pub(crate) fn from_env(name: Option<String>) -> Self {
        Self::from_ids(
            [
                trusty_mpm::core::harness_root::MANAGED_SESSION_ID_ENV,
                trusty_mpm::core::savings::CLAUDE_CODE_SESSION_ID_ENV,
            ]
            .map(|key| std::env::var(key).ok()),
            name,
        )
    }

    /// Build from the two ids, in order of precedence.
    ///
    /// Test: `owner_the_managed_session_id_comes_first_8250`.
    fn from_ids(ids: [Option<String>; 2], name: Option<String>) -> Self {
        let sessions: Vec<String> = ids
            .into_iter()
            .flatten()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .collect();
        Self {
            id: sessions.first().and_then(|id| short_id(id)),
            name,
            sessions,
        }
    }
}

/// The first 8 characters of a session id, lowercase, when they are hex.
fn short_id(id: &str) -> Option<String> {
    let short = id.get(..8)?;
    short
        .bytes()
        .all(|b| b.is_ascii_hexdigit())
        .then(|| short.to_ascii_lowercase())
}

/// What a check reads through; tests replace every part.
pub(crate) struct Ctx<'a> {
    /// Runs `gh` and `git`.
    pub(crate) runner: &'a dyn CommandRunner,
    /// Reads a worktree's marker.
    pub(crate) maker: &'a dyn Fn(&Path) -> Option<WorktreeMaker>,
    /// The calling session.
    pub(crate) me: &'a Me,
}

impl<'a> Ctx<'a> {
    /// The production context: `runner`, and markers read from disk.
    pub(crate) fn live(runner: &'a dyn CommandRunner, me: &'a Me) -> Self {
        Self {
            runner,
            maker: &worktree_maker,
            me,
        }
    }
}

/// One answer and what it rests on. All text is already [`clean`].
#[derive(Debug, Clone)]
pub(crate) struct Finding {
    /// The issue asked about.
    pub(crate) issue: u64,
    /// The answer.
    pub(crate) answer: Answer,
    /// Why.
    pub(crate) reason: String,
    /// The session the comments name as owner, or the assigned login.
    pub(crate) owner: Option<Holder>,
    /// The comments name the calling session as owner.
    pub(crate) i_hold: bool,
    /// The number is a pull request, which nobody claims.
    pub(crate) pull_request: bool,
    /// The issue is closed.
    pub(crate) closed: bool,
    /// Work that exists for the issue.
    pub(crate) work: Vec<String>,
    /// PRs and commits that only mention it.
    pub(crate) mentions: Vec<String>,
    /// What the calling session can do about an unclear answer.
    pub(crate) next: Option<String>,
}

impl Finding {
    /// Whether work on the issue may start or go on.
    pub(crate) fn may_go_on(&self) -> bool {
        matches!(self.answer, Answer::Free | Answer::Mine)
    }

    /// The machine-readable form.
    ///
    /// Test: `owner_prints_text_and_json_8250`.
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "issue": self.issue,
            "answer": self.answer.word(),
            "exit_code": self.answer.exit_code(),
            "reason": self.reason,
            "owner": self.owner.as_ref().map(|o| serde_json::json!({
                "session": (!o.name.is_empty()).then_some(&o.name),
                "id": o.id,
                "login": o.login,
            })),
            "closed": self.closed,
            "work": self.work,
            "mentions": self.mentions,
            "next": self.next,
            "caution": CAUTION,
        })
    }

    /// The form for people.
    ///
    /// Test: `owner_prints_text_and_json_8250`.
    pub(crate) fn to_text(&self) -> String {
        let mut out = format!("#{}: {} — {}", self.issue, self.answer.word(), self.reason);
        if self.closed {
            out.push_str("\n  the issue is closed");
        }
        for item in &self.work {
            out.push_str(&format!("\n  work: {item}"));
        }
        for item in &self.mentions {
            out.push_str(&format!("\n  only mentions the issue: {item}"));
        }
        if let Some(next) = &self.next {
            out.push_str(&format!("\n  next: {next}"));
        }
        out.push_str(&format!("\n  note: {CAUTION}"));
        out
    }
}

/// `tm issue owner <N> [--json]`: print the answer and return its exit code.
pub(crate) fn run(runner: &dyn CommandRunner, issue: u64, json: bool) -> i32 {
    let me = Me::from_env(session_name());
    let finding = check(&Ctx::live(runner, &me), issue, None);
    if json {
        println!("{}", finding.to_json());
    } else {
        println!("{}", finding.to_text());
    }
    finding.answer.exit_code()
}

/// The calling session's name, as `tm pr open` resolves it.
pub(crate) fn session_name() -> Option<String> {
    use crate::commands::pr::open::{Preflight, RealPreflight};
    RealPreflight.session_name()
}

/// Decide who owns `issue`, in `repo` or in the checkout's repository.
///
/// Test: every `owner_*` test.
pub(crate) fn check(ctx: &Ctx, issue: u64, repo: Option<&str>) -> Finding {
    match reads::gather(ctx, issue, repo) {
        Ok(facts) => decide(ctx.me, issue, &facts),
        Err(why) => Finding {
            issue,
            answer: Answer::Unclear,
            reason: why,
            owner: None,
            i_hold: false,
            pull_request: false,
            closed: false,
            work: Vec::new(),
            mentions: Vec::new(),
            next: None,
        },
    }
}

/// The rule, over facts that were all read.
fn decide(me: &Me, issue: u64, facts: &Facts) -> Finding {
    let ledger = ledger::read(&facts.comments);
    let i_hold = ledger.doubt.is_none()
        && ledger.holder.as_ref().is_some_and(|h| {
            h.id.is_some()
                && h.id == me.id
                && h.login.as_deref().is_none_or(|l| same(l, &facts.login))
        });
    let others: Vec<&String> = facts
        .assignees
        .iter()
        .filter(|a| !same(a, &facts.login))
        .collect();
    let mut owner = ledger.holder.clone().map(|h| Holder {
        login: h.login.as_deref().map(clean),
        ..h
    });
    let (answer, reason) = if facts.pull_request {
        (Answer::Unclear, "the number is a pull request".to_string())
    } else if let Some(doubt) = &ledger.doubt {
        owner = None;
        (Answer::Unclear, doubt.clone())
    } else if let Some(holder) = &ledger.holder {
        held(me, facts, &ledger, holder, i_hold)
    } else if let Some(login) = others.first() {
        owner = Some(Holder {
            name: String::new(),
            id: None,
            login: Some(clean(login)),
        });
        let reason = format!("assigned to {}, no session claimed it", clean(login));
        (Answer::Owned, reason)
    } else {
        unheld(me, facts)
    };
    let next = (answer == Answer::Unclear && !facts.pull_request)
        .then(|| next_step(me, issue, facts, &ledger, i_hold))
        .flatten();
    Finding {
        issue,
        answer,
        reason,
        owner,
        i_hold,
        pull_request: facts.pull_request,
        closed: facts.closed,
        work: facts.work.iter().map(|w| w.what.clone()).collect(),
        mentions: facts.mentions.clone(),
        next,
    }
}

/// What makes an unclear answer clear, when the calling session can do it.
///
/// Why: a session whose own claim has an old shape is refused, so the refusal
/// must name the exact line and its place (#8250). It never helps with an issue
/// that another login or session holds.
/// Test: `owner_a_refusal_names_the_line_that_settles_it_8250`.
fn next_step(me: &Me, issue: u64, facts: &Facts, ledger: &Ledger, i_hold: bool) -> Option<String> {
    let id = me.id.as_deref()?;
    let name = me.name.as_deref().map(clean);
    let name = name.as_deref().unwrap_or("<session name>");
    if let Some(at) = ledger.near {
        let line = claim::line(name, id, "<what is in flight>");
        let url = facts.comments[at].url.as_deref().map(clean);
        let place = url.map(|u| format!(" ({u})")).unwrap_or_default();
        return Some(format!(
            "if comment {} of #{issue}{place} is your session's own claim, replace its whole \
             text with this line, then run the command again; if not, report it:\n{line}",
            at + 1
        ));
    }
    if ledger.doubt.is_some() {
        return None;
    }
    let same_checkout = "run the command in the worktree that holds that work";
    let stray = facts.work.iter().any(|w| w.by == Maker::Unknown);
    let confirmable = match &ledger.holder {
        None => true,
        Some(h) => {
            !i_hold
                && h.id != me.id
                && me.name.as_ref() == Some(&h.name)
                && h.login.as_deref().is_some_and(|l| same(l, &facts.login))
        }
    };
    if !confirmable {
        return (i_hold && stray).then(|| same_checkout.to_string());
    }
    let line = claim::line(
        name,
        id,
        &format!("{}<who>: <what is in flight>", lines::CONFIRMED),
    );
    let then = if stray {
        same_checkout
    } else {
        "run the command again"
    };
    Some(format!(
        "if the person or session that gave you the task confirms that this work is yours, post \
         this line as a new comment on #{issue}, then {then}:\n{line}"
    ))
}

/// Line 1 of the rule: a claim or handoff names the owner.
fn held(
    me: &Me,
    facts: &Facts,
    ledger: &Ledger,
    holder: &Holder,
    i_hold: bool,
) -> (Answer, String) {
    let who = describe(holder);
    let previous = ledger.previous.as_ref().and_then(|p| p.login.as_deref());
    let mine = i_hold.then_some(facts.login.as_str());
    let known = [holder.login.as_deref(), previous, mine];
    let stranger = facts
        .assignees
        .iter()
        .find(|a| !known.iter().flatten().any(|k| same(k, a)));
    if let Some(login) = stranger {
        let login = clean(login);
        return (
            Answer::Unclear,
            format!("{who} holds it, but it is assigned to {login}"),
        );
    }
    if i_hold {
        let foreign = facts.work.iter().find(|w| match &w.by {
            Maker::Me | Maker::Checkout => false,
            Maker::Login(login) => previous.is_none_or(|p| !same(p, login)),
            Maker::Unknown => true,
        });
        return match foreign {
            Some(work) => (
                Answer::Unclear,
                format!("you hold it, but nothing proves who made {}", work.what),
            ),
            None => (Answer::Mine, format!("{who} holds it, and that is you")),
        };
    }
    if holder.id.is_some() && holder.id == me.id {
        return (
            Answer::Unclear,
            format!("{who} holds it with your id, but another login posted the claim"),
        );
    }
    match &me.name {
        Some(name) if *name == holder.name => (
            Answer::Unclear,
            format!("{who} holds it: your session name without your id; a person must confirm it"),
        ),
        None if holder.id.is_none() => (
            Answer::Unclear,
            format!("{who} holds it without an id, and your session name is unknown"),
        ),
        _ => (Answer::Owned, format!("{who} holds it")),
    }
}

/// Lines 3 and 4 of the rule: no claim, and no other login is assigned.
fn unheld(me: &Me, facts: &Facts) -> (Answer, String) {
    if me.id.is_none() {
        return (
            Answer::Unclear,
            "this process has no session id, so it cannot claim".to_string(),
        );
    }
    if let Some(label) = &facts.in_progress {
        let label = clean(label);
        return (
            Answer::Unclear,
            format!("the issue has the label {label} and no claim"),
        );
    }
    // Without a claim the checkout proves nothing: it may be another's.
    match facts.work.iter().find(|w| w.by != Maker::Me) {
        Some(work) => (
            Answer::Unclear,
            format!("no claim, but there is {}", work.what),
        ),
        None => (Answer::Free, "no claim, no assignee, no work".to_string()),
    }
}

/// `session <name> (id <id>), login <login>`.
fn describe(holder: &Holder) -> String {
    let id = holder.id.as_deref().unwrap_or("none");
    let login = holder.login.as_deref().map(clean);
    let login = login.unwrap_or_else(|| "not stated".to_string());
    format!("session {} (id {id}, login {login})", holder.name)
}

/// Whether a state or label name is the in-progress state of a tracker.
///
/// Test: `owner_recognises_the_in_progress_state_8250`.
pub(crate) fn is_in_progress(name: &str) -> bool {
    let last = name.rsplit([':', '/']).next().unwrap_or(name);
    let letters: String = last.chars().filter(|c| c.is_alphanumeric()).collect();
    letters.eq_ignore_ascii_case("inprogress")
}

/// Whether `c` is a control character or an invisible formatting character.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// `text` without hidden characters, at most 200 characters long.
///
/// Test: `owner_output_carries_no_control_characters_8250`.
pub(crate) fn clean(text: &str) -> String {
    text.chars().filter(|c| !is_hidden(*c)).take(200).collect()
}
