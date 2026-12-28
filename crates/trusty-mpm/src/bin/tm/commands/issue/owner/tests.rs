//! `tm issue owner` and the claim step against a scripted world (#8250).
//!
//! No network and no repository: [`World`] answers every `gh` and `git` call,
//! and is the ticket system the claim step writes to. Names, ids and logins are
//! made up.

use std::cell::{Cell, RefCell};
use std::path::Path;

use trusty_mpm::session_manager::worktree_maker::WorktreeMaker;

use super::*;
use crate::commands::issue::config::StateModel;
use crate::commands::issue::epic::backend::GhEpicBackend;
use crate::commands::ticket::runner::CommandOutput;
use crate::commands::ticket::system::{Issue, TicketSystem};

const N: u64 = 4321;
const MY_ID: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const MY_CLAIM: &str = "Claimed by session tm-alpha (id aaaaaaaa), 2026-12-28 — a fix.";
const MY_CONFIRMED: &str =
    "Claimed by session tm-alpha (id aaaaaaaa), 2026-12-28 — confirmed by the owner: a fix.";
const BETA_CLAIM: &str = "Claimed by session tm-beta (id bbbbbbbb), 2026-12-28 — a fix.";
const HERE: &str = "/work/main";

fn sha(n: u32) -> String {
    format!("{n:040x}")
}

fn me() -> Me {
    Me::from_ids(
        [Some(MY_ID.to_string()), None],
        Some("tm-alpha".to_string()),
    )
}

/// What GitHub and git answer.
struct World {
    assignees: Vec<&'static str>,
    labels: Vec<&'static str>,
    comments: RefCell<Vec<(String, String)>>,
    /// (number, title, head branch, author, body)
    prs: Vec<(u64, String, &'static str, &'static str, String)>,
    /// (branch, merged head)
    merged: Vec<(&'static str, String)>,
    remote: Vec<(&'static str, String)>,
    local_refs: Vec<(&'static str, String)>,
    /// (path, head, branch)
    trees: Vec<(&'static str, String, Option<&'static str>)>,
    here: &'static str,
    /// (sha, message, branches that hold it)
    commits: Vec<(String, String, Vec<&'static str>)>,
    /// (ancestor, descendant)
    ancestors: Vec<(String, String)>,
    markers: Vec<(&'static str, WorktreeMaker)>,
    /// Answers used instead of the scripted ones: (part of the call, answer).
    overrides: Vec<(&'static str, CommandOutput)>,
    /// The overrides apply only after the first posted comment.
    late: Cell<bool>,
    /// A comment another session posts just before this one's first comment.
    race: RefCell<Option<(&'static str, &'static str)>>,
    title: &'static str,
    /// The state label after a transition, instead of `labels`.
    moved: RefCell<Option<String>>,
    /// Steps that report an error; see [`World::fails`].
    broken: Vec<&'static str>,
    /// Comments and label changes the claim step made.
    writes: RefCell<Vec<String>>,
    calls: RefCell<Vec<String>>,
}

impl World {
    /// An unassigned issue with no comments and no work.
    fn new() -> Self {
        Self {
            assignees: vec![],
            labels: vec![],
            comments: RefCell::default(),
            prs: vec![],
            merged: vec![],
            remote: vec![],
            local_refs: vec![],
            trees: vec![(HERE, sha(1), Some("main"))],
            here: HERE,
            commits: vec![],
            ancestors: vec![],
            markers: vec![],
            overrides: vec![],
            late: Cell::new(false),
            race: RefCell::default(),
            title: "a thing",
            moved: RefCell::default(),
            broken: vec![],
            writes: RefCell::default(),
            calls: RefCell::default(),
        }
    }

    fn says(self, login: &str, body: &str) -> Self {
        let comment = (login.to_string(), body.to_string());
        self.comments.borrow_mut().push(comment);
        self
    }

    /// A branch with its worktree, both named after the issue.
    fn tree(mut self, path: &'static str, head: u32, branch: &'static str) -> Self {
        self.trees.push((path, sha(head), Some(branch)));
        self.local_refs.push((branch, sha(head)));
        self
    }

    /// An error when `step` is broken. A `-late` step fails after it took effect.
    fn fails(&self, step: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.broken.iter().any(|b| *b == step), "{step} is broken");
        Ok(())
    }

    fn label_names(&self) -> Vec<String> {
        match &*self.moved.borrow() {
            Some(label) => vec![label.clone()],
            None => self.labels.iter().map(|l| (*l).to_string()).collect(),
        }
    }

    fn check_as(&self, me: &Me) -> Finding {
        let maker = |path: &Path| {
            self.markers
                .iter()
                .find(|(p, _)| Path::new(p) == path)
                .map(|(_, m)| m.clone())
        };
        let ctx = Ctx {
            runner: self,
            maker: &maker,
            me,
        };
        check(&ctx, N, None)
    }

    fn check(&self) -> Finding {
        self.check_as(&me())
    }

    fn answer(&self) -> Answer {
        self.check().answer
    }

    /// `tm issue transition <N> <to>`.
    fn transition(&self, to: &str) -> anyhow::Result<()> {
        self.transition_with(to, "the parser fix")
    }

    /// `tm issue transition <N> status:in-progress --note <note>`.
    fn start_with(&self, note: &str) -> anyhow::Result<()> {
        self.transition_with(START, note)
    }

    fn transition_with(&self, to: &str, note: &str) -> anyhow::Result<()> {
        let me = me();
        let ctx = Ctx {
            runner: self,
            maker: &|_: &Path| None,
            me: &me,
        };
        let epic = GhEpicBackend::new(NoCalls);
        claim::transition(self, &epic, &ctx, &model(), N, to, Some(note)).map(|_| ())
    }

    fn reply(&self, call: &str) -> String {
        let after = |mark: &str| {
            let rest = call.split(mark).nth(1).unwrap_or_default();
            rest.split(' ').next().unwrap_or_default().to_string()
        };
        let lines = |refs: Vec<(&str, &str)>| -> String {
            refs.iter()
                .map(|(name, tip)| format!("{tip}\trefs/heads/{name}\n"))
                .collect()
        };
        let users = |names: &[&str]| -> Vec<serde_json::Value> {
            names
                .iter()
                .map(|n| serde_json::json!({ "login": n }))
                .collect()
        };
        if call.contains("/comments?per_page=100") {
            let all: Vec<_> = self
                .comments
                .borrow()
                .iter()
                .map(|(l, b)| serde_json::json!({"user": {"login": l}, "body": b}))
                .collect();
            return serde_json::json!(all).to_string();
        }
        if call.contains(&format!("/issues/{N}")) {
            let labels: Vec<_> = self
                .label_names()
                .iter()
                .map(|l| serde_json::json!({ "name": l }))
                .collect();
            return serde_json::json!({
                "number": N, "state": "open", "labels": labels,
                "assignees": users(&self.assignees),
                "comments": self.comments.borrow().len(),
            })
            .to_string();
        }
        if call.starts_with("gh api user") {
            return "alice\n".to_string();
        }
        if call.contains("--state open") {
            let prs: Vec<_> = self
                .prs
                .iter()
                .map(|(number, title, head, author, body)| {
                    serde_json::json!({"number": number, "title": title, "headRefName": head,
                        "author": {"login": author}, "body": body})
                })
                .collect();
            return serde_json::json!(prs).to_string();
        }
        if call.contains("--state merged") {
            let branch = after("--head=");
            let heads: Vec<_> = self
                .merged
                .iter()
                .filter(|(name, _)| *name == branch)
                .map(|(_, head)| serde_json::json!({ "headRefOid": head }))
                .collect();
            return serde_json::json!(heads).to_string();
        }
        if call.starts_with("git ls-remote") {
            return lines(self.remote.iter().map(|(n, s)| (*n, s.as_str())).collect());
        }
        if call.contains("--contains=") {
            let commit = after("--contains=");
            let held = self.commits.iter().find(|(s, _, _)| *s == commit);
            let held = held.map(|(_, _, b)| b.clone()).unwrap_or_default();
            let local = self.local_refs.iter().filter(|(n, _)| held.contains(n));
            return lines(local.map(|(n, s)| (*n, s.as_str())).collect());
        }
        if call.starts_with("git for-each-ref") {
            return lines(
                self.local_refs
                    .iter()
                    .map(|(n, s)| (*n, s.as_str()))
                    .collect(),
            );
        }
        if call.contains("--show-toplevel") {
            return format!("{}\n", self.here);
        }
        if call.starts_with("git worktree list") {
            return self
                .trees
                .iter()
                .map(|(path, head, branch)| {
                    let on =
                        branch.map_or("detached".to_string(), |b| format!("branch refs/heads/{b}"));
                    format!("worktree {path}\nHEAD {head}\n{on}\n\n")
                })
                .collect();
        }
        if call.starts_with("git log") {
            let record = |(s, m, _): &(String, String, Vec<&str>)| format!("{s}\x1f{m}\x1e\n");
            return self.commits.iter().map(record).collect();
        }
        panic!("World: no answer for `{call}`")
    }
}

impl CommandRunner for World {
    fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<CommandOutput> {
        let call = format!("{program} {}", args.join(" "));
        self.calls.borrow_mut().push(call.clone());
        let armed = !self.late.get() || !self.writes.borrow().is_empty();
        let hit = self.overrides.iter().find(|(part, _)| call.contains(part));
        if let Some((_, out)) = hit.filter(|_| armed) {
            return Ok(out.clone());
        }
        if call.contains("merge-base --is-ancestor") {
            let pair = (args[2].to_string(), args[3].to_string());
            return Ok(output(self.ancestors.contains(&pair), ""));
        }
        Ok(output(true, &self.reply(&call)))
    }
}

impl TicketSystem for World {
    fn name(&self) -> &'static str {
        "world"
    }
    fn validate(&self, issue: u64) -> anyhow::Result<Issue> {
        if !self.writes.borrow().is_empty() {
            self.fails("state read")?;
        }
        Ok(Issue {
            number: issue,
            title: self.title.to_string(),
            body: String::new(),
            labels: self.label_names(),
            assignees: vec![],
            open: true,
        })
    }
    fn comment(&self, _issue: u64, body: &str) -> anyhow::Result<()> {
        let step = ["Claimed", "Withdrawn", "tm issue transition"]
            .into_iter()
            .find(|s| body.starts_with(s))
            .expect("a known comment");
        self.fails(step)?;
        if let Some((login, other)) = self.race.borrow_mut().take() {
            let other = (login.to_string(), other.to_string());
            self.comments.borrow_mut().push(other);
        }
        let mine = ("alice".to_string(), body.to_string());
        self.comments.borrow_mut().push(mine);
        self.writes.borrow_mut().push(body.to_string());
        self.fails(&format!("{step}-late"))
    }
    fn add_label(&self, _issue: u64, label: &str) -> anyhow::Result<()> {
        self.fails("label")?;
        self.moved.replace(Some(label.to_string()));
        self.writes.borrow_mut().push(format!("label {label}"));
        self.fails("label-late")
    }
    fn swap_labels(&self, issue: u64, add: &str, _remove: &str) -> anyhow::Result<()> {
        self.add_label(issue, add)
    }
}

/// The epic backend: an ordinary title must not reach it, a phase fails on it.
struct NoCalls;

impl CommandRunner for NoCalls {
    fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<CommandOutput> {
        anyhow::bail!("unexpected call: {program} {args:?}")
    }
}

fn output(success: bool, stdout: &str) -> CommandOutput {
    CommandOutput {
        success,
        stdout: stdout.to_string(),
        stderr: String::new(),
    }
}

fn model() -> StateModel {
    let yaml = r#"
version: 1
label_config: { base: "", approved: "", blast_prefix: "", status_prefix: "status:" }
states:
  - { name: open, gh_state: open, order: 0 }
  - { name: "status:in-progress", label: { name: "status:in-progress", color: "AABBCC" }, order: 1 }
  - { name: "status:coded", label: { name: "status:coded", color: "AABBCC" }, order: 2 }
  - { name: "status:merged", label: { name: "status:merged", color: "AABBCC" }, order: 3 }
transitions:
  - { from: open, to: "status:in-progress", trigger: executor_start }
  - { from: "status:in-progress", to: "status:coded", trigger: executor_complete }
assignee_model: { strategy: unchanged, per_state: {} }
"#;
    serde_yaml::from_str(yaml).expect("model parses")
}

// ── the answer ───────────────────────────────────────────────────────────

#[test]
fn owner_an_unassigned_issue_is_free_8250() {
    assert_eq!(World::new().answer(), Answer::Free);
    let mut world = World::new();
    world.assignees = vec!["Alice"];
    world.labels = vec!["ws/tm-beta"];
    assert_eq!(
        world.answer(),
        Answer::Free,
        "own login; a ws/ label is no claim"
    );
}

/// The case of 2026-12-28: assigned to and claimed by a session elsewhere.
#[test]
fn owner_a_claim_from_another_installation_is_owned_8250() {
    let old = "Claimed by session tm-beta, 2026-12-28 — fix starting.\n\nNew report: more.";
    for claim in [old, BETA_CLAIM] {
        let mut world = World::new().says("beta-login", claim);
        world.assignees = vec!["beta-login"];
        world.labels = vec!["status:in-progress"];
        let found = world.check();
        assert_eq!(found.answer, Answer::Owned, "{}", found.to_text());
        let owner = found.owner.expect("an owner");
        assert_eq!(owner.name, "tm-beta");
        assert_eq!(owner.login.as_deref(), Some("beta-login"));
    }
}

#[test]
fn owner_another_assignee_without_a_claim_is_owned_8250() {
    let mut world = World::new();
    world.assignees = vec!["alice", "gamma-login"];
    let found = world.check();
    assert_eq!(found.answer, Answer::Owned);
    let owner = found.owner.expect("an owner");
    assert_eq!(owner.login.as_deref(), Some("gamma-login"));
}

#[test]
fn owner_two_sessions_on_one_login_are_told_apart_by_id_8250() {
    assert_eq!(World::new().says("alice", MY_CLAIM).answer(), Answer::Mine);
    let world = World::new().says("alice", BETA_CLAIM);
    assert_eq!(world.answer(), Answer::Owned);
    // The same name with another id, or with none, needs a confirmation.
    for claim in [
        "Claimed by session tm-alpha (id cccccccc), 2026-12-28.",
        "Claimed by session tm-alpha, 2026-12-28.",
    ] {
        assert_eq!(World::new().says("alice", claim).answer(), Answer::Unclear);
        let world = World::new()
            .says("alice", claim)
            .says("alice", MY_CONFIRMED);
        assert_eq!(world.answer(), Answer::Mine);
        let world = World::new().says("alice", claim).says("alice", MY_CLAIM);
        assert_eq!(world.answer(), Answer::Unclear, "nobody confirmed it");
    }
    // Another name with this session's id is this session, renamed.
    let renamed = "Claimed by session tm-old (id aaaaaaaa), 2026-12-28.";
    assert_eq!(World::new().says("alice", renamed).answer(), Answer::Mine);
    // This session's id in another login's claim is not proof.
    let world = World::new().says("beta-login", MY_CLAIM);
    assert_eq!(world.answer(), Answer::Unclear);
}

#[test]
fn owner_of_two_claims_the_earlier_wins_8250() {
    let world = World::new()
        .says("alice", MY_CLAIM)
        .says("alice", BETA_CLAIM);
    assert_eq!(world.answer(), Answer::Mine);
    let world = World::new()
        .says("alice", BETA_CLAIM)
        .says("alice", MY_CLAIM);
    assert_eq!(world.answer(), Answer::Owned);
}

#[test]
fn owner_a_withdrawal_ends_the_claim_for_good_8250() {
    let gone = "Withdrawn by session tm-beta (id bbbbbbbb), 2026-12-28.";
    let world = World::new().says("alice", BETA_CLAIM).says("alice", gone);
    assert_eq!(world.answer(), Answer::Free);
    let world = world.says("alice", MY_CLAIM);
    assert_eq!(world.answer(), Answer::Mine, "changed ownership");
    // A claim that was not valid when posted does not come back.
    let world = World::new()
        .says("alice", BETA_CLAIM)
        .says("alice", MY_CLAIM)
        .says("alice", gone);
    assert_eq!(world.answer(), Answer::Free);
}

#[test]
fn owner_handoff_moves_the_issue_8250() {
    let handoff = "Handed off by session tm-beta (id bbbbbbbb) to session tm-alpha \
                   (id aaaaaaaa), 2026-12-28.";
    let mut world = World::new()
        .says("beta-login", BETA_CLAIM)
        .says("beta-login", handoff);
    world.assignees = vec!["beta-login"];
    assert_eq!(
        world.answer(),
        Answer::Mine,
        "the previous owner is assigned"
    );
    // The previous owner's PR moves with the issue; a third login's does not.
    let head = "fix/4321-a";
    world.prs = vec![(7, "a (#4321)".into(), head, "beta-login", String::new())];
    assert_eq!(world.answer(), Answer::Mine);
    world.prs[0].3 = "gamma-login";
    assert_eq!(world.answer(), Answer::Unclear);
    world.prs.clear();
    world.assignees = vec!["gamma-login"];
    assert_eq!(world.answer(), Answer::Unclear, "a third login is assigned");
}

#[test]
fn owner_a_handoff_that_is_not_the_owners_changes_nothing_8250() {
    let to_me = "to session tm-alpha (id aaaaaaaa), 2026-12-28.";
    for (login, from) in [
        ("gamma-login", "tm-beta (id cccccccc)"),
        ("beta-login", "tm-beta (id cccccccc)"),
        ("beta-login", "tm-beta"),
    ] {
        let world = World::new()
            .says("beta-login", BETA_CLAIM)
            .says(login, &format!("Handed off by session {from} {to_me}"));
        assert_eq!(world.answer(), Answer::Owned, "{login} {from}");
    }
}

/// REGRESSION (#8250 D1): the short id is public. Any login that typed it could
/// withdraw after a handoff, and the answer was free.
#[test]
fn owner_after_a_handoff_another_login_makes_it_unclear_8250() {
    let handoff = "Handed off by session tm-beta (id bbbbbbbb) to session tm-alpha \
                   (id aaaaaaaa), 2026-12-28.";
    let ends = "Withdrawn by session tm-alpha (id aaaaaaaa), 2026-12-28.";
    let onward = "Handed off by session tm-alpha (id aaaaaaaa) to session tm-gamma \
                  (id cccccccc), 2026-12-28.";
    let handed = || {
        World::new()
            .says("beta-login", BETA_CLAIM)
            .says("beta-login", handoff)
    };
    for line in [ends, onward, MY_CLAIM] {
        let world = handed().says("gamma-login", line);
        assert_eq!(world.answer(), Answer::Unclear, "{line}");
        let world = world.says("gamma-login", ends);
        assert_eq!(world.answer(), Answer::Unclear, "{line}, then withdrawn");
    }
    assert_eq!(handed().says("beta-login", ends).answer(), Answer::Free);
    // The same for a plain claim.
    let gone = "Withdrawn by session tm-beta (id bbbbbbbb), 2026-12-28.";
    let world = World::new().says("beta-login", BETA_CLAIM);
    assert_eq!(world.says("gamma-login", gone).answer(), Answer::Unclear);
}

/// REGRESSION (#8250 B5): the word in any note replaced the holder.
#[test]
fn owner_only_the_fixed_phrase_confirms_a_claim_8250() {
    let old = "Claimed by session tm-alpha (id cccccccc), 2026-12-28.";
    for (text, want) in [
        ("the bug is confirmed.", Answer::Unclear),
        ("Confirmed by the owner: a fix.", Answer::Unclear),
        ("a fix, confirmed by the owner.", Answer::Unclear),
        ("confirmed by ", Answer::Unclear),
        ("confirmed by the owner: a fix.", Answer::Mine),
    ] {
        let claim = format!("Claimed by session tm-alpha (id aaaaaaaa), 2026-12-28 — {text}");
        let world = World::new().says("alice", old).says("alice", &claim);
        assert_eq!(world.answer(), want, "{text}");
    }
}

/// REGRESSION (#8250 B1): these seven shapes are on real issues. They were
/// skipped, so the answer could be free.
#[test]
fn owner_an_old_claim_shape_is_unclear_8250() {
    for claim in [
        "Claimed, 2026-12-28: work starting now. Branch: `feat/4321-parser-rules`.",
        "Claimed, 2026-12-27: work on the parser fix starts now.",
        "Claimed 2026-12-27 — fix in flight (workstream `ws/tm-beta`).",
        "Claimed, 2026-12-26: work on the fix has started.",
        "Claimed, 2026-12-26: work has started, on one branch with [#4322](https://x.test/4322).",
        "Claimed, 2026-12-26: work has started, on one branch with #4320.",
        "Claimed 2026-12-26: the fix is on a branch that is not pushed. As reported: 1 passed.",
    ] {
        let found = World::new().says("alice", claim).check();
        assert_eq!(found.answer, Answer::Unclear, "{claim}");
        assert!(found.next.is_some(), "{claim}");
    }
    for claim in [
        "Withdrawn, 2026-12-28.",
        "- handed off to tm-beta",
        "**CLAIMED**",
    ] {
        assert_eq!(World::new().says("alice", claim).answer(), Answer::Unclear);
    }
}

/// The printed line, put where the text says, makes the same command go on.
#[test]
fn owner_a_refusal_names_the_line_that_settles_it_8250() {
    let refused = |world: &World| -> (String, String) {
        let error = world.transition(START).expect_err("refused").to_string();
        let line = error.lines().find(|l| l.starts_with("Claimed by session "));
        (line.expect("a claim line").to_string(), error)
    };
    // An old shape: its own comment gets the line as its new text.
    let old = "Claimed, 2026-12-26: work on the fix has started.";
    let world = World::new().says("alice", "hello").says("alice", old);
    let (line, error) = refused(&world);
    assert!(error.contains("comment 2 of #4321"), "{error}");
    world.comments.borrow_mut()[1].1 = line;
    world.transition(START).expect("goes on");
    // My name without my id, and work in progress without a claim: a new comment.
    let no_id = World::new().says("alice", "Claimed by session tm-alpha, 2026-12-28.");
    let mut in_progress = World::new();
    in_progress.labels = vec!["status:in-progress"];
    for world in [no_id, in_progress] {
        let (line, error) = refused(&world);
        assert!(error.contains("a new comment on #4321"), "{error}");
        let world = world.says("alice", &line);
        world.transition(START).expect("goes on");
    }
    // Another session's issue: no line to take it over with.
    let world = World::new().says("alice", BETA_CLAIM);
    assert_eq!(world.check().next, None);
}

#[test]
fn owner_a_replaced_stale_claim_is_unclear_8250() {
    let claim = "Claimed by session tm-beta (id bbbbbbbb), 2026-12-28 — replaces the stale \
                 claim of tm-alpha; both parts checked.";
    let world = World::new().says("alice", MY_CLAIM).says("alice", claim);
    assert_eq!(world.answer(), Answer::Unclear);
}

#[test]
fn owner_an_unreadable_claim_line_is_unclear_8250() {
    let near = "> Claimed by session tm-beta (id bbbbbbbb), 2026-12-28.";
    for world in [
        World::new().says("beta-login", near),
        World::new()
            .says("alice", MY_CLAIM)
            .says("beta-login", near),
        World::new()
            .says("beta-login", near)
            .says("alice", MY_CLAIM),
    ] {
        assert_eq!(world.answer(), Answer::Unclear);
    }
}

#[test]
fn owner_without_a_session_id_nothing_is_free_8250() {
    let nobody = Me::from_ids([None, Some("not-a-session".to_string())], None);
    assert_eq!(nobody.id, None);
    assert_eq!(World::new().check_as(&nobody).answer, Answer::Unclear);
    let world = World::new().says("beta-login", BETA_CLAIM);
    assert_eq!(world.check_as(&nobody).answer, Answer::Owned);
}

#[test]
fn owner_the_managed_session_id_comes_first_8250() {
    let ids = [Some(MY_ID.to_string()), Some("bbbbbbbb-1".to_string())];
    let me = Me::from_ids(ids, None);
    assert_eq!(me.id.as_deref(), Some("aaaaaaaa"));
    let me = Me::from_ids(
        [Some(" ".to_string()), Some("BBBBBBBB-1".to_string())],
        None,
    );
    assert_eq!(me.id.as_deref(), Some("bbbbbbbb"));
}

#[test]
fn owner_a_pull_request_number_is_marked_8250() {
    let mut world = World::new();
    let pr = r#"{"number":4321,"state":"open","assignees":[],"labels":[],"comments":0,
        "pull_request":{}}"#;
    world.overrides = vec![("issues/4321", output(true, pr))];
    let found = world.check();
    assert!(found.pull_request);
    assert_eq!(found.answer, Answer::Unclear);
}

// ── work that exists for the issue ───────────────────────────────────────

#[test]
fn owner_work_without_a_claim_is_unclear_8250() {
    let mut in_progress = World::new();
    in_progress.labels = vec!["status:in-progress"];
    let mut pr = World::new();
    pr.prs = vec![(7, "a fix".into(), "fix/x", "alice", "Refs #4321".into())];
    let mut remote = World::new();
    remote.remote = vec![("fix/4321-a", sha(5))];
    let tree = World::new().tree("/work/wt/4321-a", 5, "fix/4321-a");
    let mut commit = World::new();
    commit.local_refs = vec![("fix/other", sha(5))];
    commit.commits = vec![(sha(5), "fix: a thing (#4321)".into(), vec!["fix/other"])];
    for (name, world) in [
        ("in progress", in_progress),
        ("open PR", pr),
        ("remote branch", remote),
        ("worktree", tree),
        ("unpushed commit", commit),
    ] {
        assert_eq!(world.answer(), Answer::Unclear, "{name}");
        let world = world.says("alice", MY_CLAIM);
        let want = if name == "in progress" {
            Answer::Mine
        } else {
            Answer::Unclear
        };
        assert_eq!(world.answer(), want, "{name}, claimed, maker unknown");
    }
}

#[test]
fn owner_own_work_does_not_count_8250() {
    let path = "/work/wt/4321-a";
    let full = |id: &str| id.to_string();
    // The checkout the command runs in counts as own only under a claim.
    let mut here = World::new().tree(path, 5, "fix/4321-a");
    here.here = path;
    here.remote = vec![("fix/4321-a", sha(5)), ("fix/4321-pushed", sha(5))];
    here.prs = vec![(7, "a (#4321)".into(), "fix/4321-a", "alice", String::new())];
    here.commits = vec![(sha(5), "x (#4321)".into(), vec!["fix/4321-a"])];
    assert_eq!(here.answer(), Answer::Unclear, "no claim");
    let mut here = here.says("alice", MY_CLAIM);
    assert_eq!(here.answer(), Answer::Mine);
    here.markers = vec![(path, WorktreeMaker::Session(full("bbbbbbbb-0")))];
    assert_eq!(here.answer(), Answer::Unclear, "another session's worktree");
    // A marker that names this session proves it from anywhere.
    let mut marked = World::new().tree(path, 5, "fix/4321-a");
    marked.markers = vec![(path, WorktreeMaker::AgentOf(full(MY_ID)))];
    assert_eq!(marked.answer(), Answer::Free);
    assert_eq!(marked.says("alice", MY_CLAIM).answer(), Answer::Mine);
}

#[test]
fn owner_a_merged_branch_with_newer_commits_counts_8250() {
    let mut world = World::new().tree("/work/wt/4321-a", 5, "fix/4321-a");
    world.remote = vec![("fix/4321-a", sha(5))];
    world.commits = vec![(sha(5), "x (#4321)".into(), vec!["fix/4321-a"])];
    world.merged = vec![("fix/4321-a", sha(5))];
    assert_eq!(world.answer(), Answer::Free, "the merged head is the tip");
    world.merged = vec![("fix/4321-a", sha(6))];
    assert_eq!(world.answer(), Answer::Unclear, "the tip has newer commits");
    world.ancestors = vec![(sha(5), sha(6))];
    assert_eq!(
        world.answer(),
        Answer::Free,
        "the tip is behind the merged head"
    );
}

#[test]
fn owner_an_unpushed_commit_on_a_detached_worktree_counts_8250() {
    let mut world = World::new();
    world.trees.push(("/work/wt/loose", sha(6), None));
    world.commits = vec![(sha(5), "x (#4321)".into(), vec![])];
    world.ancestors = vec![(sha(5), sha(6))];
    let found = world.check();
    assert_eq!(found.answer, Answer::Unclear);
    assert!(found.reason.contains("/work/wt/loose"), "{}", found.reason);
    let calls = world.calls.borrow();
    let log = calls.iter().find(|c| c.starts_with("git log"));
    assert!(log.expect("git log ran").contains(" --all "));
}

#[test]
fn owner_a_mention_is_reported_and_is_not_work_8250() {
    let mut world = World::new();
    world.prs = vec![(7, "b".into(), "fix/x", "alice", "See #4321 too.".into())];
    world.commits = vec![(sha(5), "docs: b\n\nAs in #4321.".into(), vec![])];
    let found = world.check();
    assert_eq!(found.answer, Answer::Free);
    assert_eq!(found.mentions.len(), 2, "{:?}", found.mentions);
}

#[test]
fn owner_a_longer_number_is_not_the_issue_8250() {
    let mut world = World::new().tree("/work/wt/43210-b", 5, "fix/14321-b");
    world.remote = vec![("fix/43211", sha(6))];
    world.prs = vec![(7, "b (#43210)".into(), "x", "alice", "Refs #14321".into())];
    world.commits = vec![(sha(5), "b (#43219)".into(), vec!["fix/14321-b"])];
    let found = world.check();
    assert_eq!(found.answer, Answer::Free, "{}", found.to_text());
    assert!(found.mentions.is_empty(), "{:?}", found.mentions);
}

// ── reads that fail, are cut off, or do not parse ────────────────────────

/// A world in which every read happens, and whose answer is `mine`.
fn every_read() -> World {
    let mut world = World::new()
        .tree("/work/wt/4321-a", 5, "fix/4321-a")
        .says("alice", MY_CLAIM);
    world.here = "/work/wt/4321-a";
    world.commits = vec![(sha(5), "x (#4321)".into(), vec!["fix/4321-a"])];
    world
}

/// One part of each call, in the order the reads run.
const READS: [&str; 12] = [
    "issues/4321",
    "/comments?per_page=100",
    "api user",
    "--state open",
    "ls-remote",
    "--format=%(objectname)%09%(refname) refs/heads",
    "rev-parse --show-toplevel",
    "worktree list",
    "--state merged",
    "git log",
    "--contains=",
    "for-each-ref",
];

/// REGRESSION guard: each arm answers `mine` when its error is dropped.
#[test]
fn owner_every_failed_read_is_unclear_8250() {
    assert_eq!(every_read().answer(), Answer::Mine, "the baseline");
    for read in READS {
        let mut world = every_read();
        world.overrides = vec![(read, output(false, ""))];
        assert_eq!(world.answer(), Answer::Unclear, "{read}");
    }
}

#[test]
fn owner_every_unparsable_read_is_unclear_8250() {
    for read in READS.into_iter().filter(|r| !r.contains("rev-parse")) {
        for text in ["{", "not a list\n"] {
            let mut world = every_read();
            world.overrides = vec![(read, output(true, text))];
            assert_eq!(world.answer(), Answer::Unclear, "{read}: {text:?}");
        }
    }
    // Text that parses in part, or answers another question.
    let issue = |n: u64, state: &str| {
        format!(r#"{{"number":{n},"state":"{state}","assignees":[],"labels":[],"comments":0}}"#)
    };
    let good = sha(5);
    let deleted = format!(r#"[{{"user":null,"body":"{BETA_CLAIM}"}}]"#);
    for (read, text) in [
        ("issues/4321", issue(4322, "open")),
        ("issues/4321", issue(N, "odd")),
        ("/comments", String::new()),
        (
            "/comments",
            r#"[{"user":{"login":"a"},"body":"x"}][{"#.into(),
        ),
        ("/comments", deleted),
        ("api user", String::new()),
        ("ls-remote", format!("{good}\trefs/heads/a\n{good}")),
        ("worktree list", String::new()),
        ("worktree list", "worktree /a\nHEAD 12\ndetached\n".into()),
        ("worktree list", format!("worktree /a\nHEAD {good}\n")),
        ("--state merged", r#"[{"headRefOid":"12"}]"#.into()),
        ("git log", format!("{good}\x1fx (#4321)")),
    ] {
        let mut world = every_read();
        world.overrides = vec![(read, output(true, &text))];
        assert_eq!(world.answer(), Answer::Unclear, "{read}: {text:?}");
    }
}

#[test]
fn owner_every_cut_off_read_is_unclear_8250() {
    // The issue reports two comments and the listing holds one.
    let mut world = every_read();
    let issue = r#"{"number":4321,"state":"open","assignees":[],"labels":[],"comments":2}"#;
    let page = serde_json::json!([{"user": {"login": "alice"}, "body": MY_CLAIM}]).to_string();
    world.overrides = vec![
        ("/comments", output(true, &page)),
        ("issues/4321", output(true, issue)),
    ];
    assert_eq!(world.answer(), Answer::Unclear, "comments");

    let full = |item: serde_json::Value, n: usize| serde_json::json!(vec![item; n]).to_string();
    let pr = serde_json::json!({"number": 1, "title": "x", "headRefName": "x",
        "author": {"login": "alice"}, "body": ""});
    let head = serde_json::json!({ "headRefOid": sha(5) });
    let commit = format!("{}\x1fno number\x1e\n", sha(5));
    for (read, text) in [
        ("--state open", full(pr, reads::OPEN_PR_LIMIT)),
        ("--state merged", full(head, reads::MERGED_PR_LIMIT)),
        ("git log", commit.repeat(reads::COMMIT_LIMIT + 1)),
    ] {
        let mut world = every_read();
        world.overrides = vec![(read, output(true, &text))];
        assert_eq!(world.answer(), Answer::Unclear, "{read}");
    }
}

/// gh prints one array per page in some versions; every page is read.
#[test]
fn owner_reads_every_page_of_comments_8250() {
    let mut world = World::new();
    let page = |body: &str| {
        serde_json::json!([{"user": {"login": "beta-login"}, "body": body}]).to_string()
    };
    let pages = format!("{}{}", page("hello"), page(BETA_CLAIM));
    world.overrides = vec![("/comments", output(true, &pages))];
    assert_eq!(world.answer(), Answer::Owned);
}

// ── the fixed lines ──────────────────────────────────────────────────────

#[test]
fn owner_lines_parse_the_three_fixed_forms_8250() {
    use super::lines::{Line, Scan, Who, scan};
    let who = |name: &str, id: Option<&str>| Who {
        name: name.to_string(),
        id: id.map(str::to_string),
    };
    let beta = who("tm-beta", Some("bbbbbbbb"));
    let claimed = |who: Who, confirmed: bool| Line::Claimed { who, confirmed };
    for (body, want) in [
        (BETA_CLAIM, claimed(beta.clone(), false)),
        (
            "\nClaimed by session tm-beta, 2026-12-28.\n\nMore text.",
            claimed(who("tm-beta", None), false),
        ),
        (
            MY_CONFIRMED,
            claimed(who("tm-alpha", Some("aaaaaaaa")), true),
        ),
        (
            "Withdrawn by session tm-beta (id BBBBBBBB), 2026-12-28.",
            Line::Withdrawn(beta.clone()),
        ),
        (
            "Handed off by session tm-beta (id bbbbbbbb) to session tm-alpha (id aaaaaaaa), \
             2026-12-28.",
            Line::HandedOff {
                from: beta,
                to: who("tm-alpha", Some("aaaaaaaa")),
            },
        ),
    ] {
        assert_eq!(scan(body), Scan::Fixed(want), "{body}");
    }
}

#[test]
fn owner_lines_near_misses_are_not_skipped_8250() {
    use super::lines::{Scan, scan};
    for body in [
        "claimed by session tm-beta (id bbbbbbbb), 2026-12-28.",
        "**Claimed by session tm-beta (id bbbbbbbb), 2026-12-28.**",
        "Claimed by the session named in the label.",
        "Claimed by session tm-beta — in flight.",
        "Claimed by session tm-beta (id bbbb), 2026-12-28.",
        "Claimed by session tm-beta (id bbbbbbbb-0000), 2026-12-28.",
        "Claimed by session tm-beta (id bbbbbbbb), 2026-02-30.",
        "Claimed by session tm-beta (id bbbbbbbb), 2026-12-28, later.",
        "Claimed by session tm\u{202e}beta (id bbbbbbbb), 2026-12-28.",
        "Done. Claimed by session tm-beta, 2026-12-28.",
        "Status.\n\nClaimed by session tm-beta (id bbbbbbbb), 2026-12-28.",
        "```\nClaimed by session tm-beta (id bbbbbbbb), 2026-12-28.\n```",
        "Withdrawn by session tm-beta (id bbbbbbbb), 2026-12-28. Or not.",
        "Handed off by session tm-beta (id bbbbbbbb) to session tm-alpha, 2026-12-28.",
        "Handed off by session tm-beta (id bbbbbbbb) to tm-alpha.",
    ] {
        assert_eq!(scan(body), Scan::Near, "{body}");
    }
    for body in ["", "The parser claimed too much memory.", "Fix is in PR 7."] {
        assert_eq!(scan(body), Scan::Nothing, "{body}");
    }
}

#[test]
fn owner_recognises_the_in_progress_state_8250() {
    for name in ["status:in-progress", "In Progress", "status/in_progress"] {
        assert!(is_in_progress(name), "{name}");
    }
    for name in ["status:coded", "open", "not-in-progress"] {
        assert!(!is_in_progress(name), "{name}");
    }
}

// ── output ───────────────────────────────────────────────────────────────

#[test]
fn owner_each_answer_has_its_own_exit_code_8250() {
    let all = [Answer::Free, Answer::Mine, Answer::Owned, Answer::Unclear];
    assert_eq!(all.map(Answer::exit_code), [0, 10, 11, 12]);
    let words = all.map(Answer::word);
    assert_eq!(words, ["free", "mine", "owned", "unclear"]);
}

#[test]
fn owner_prints_text_and_json_8250() {
    let found = World::new().says("beta-login", BETA_CLAIM).check();
    let text = found.to_text();
    assert!(text.starts_with("#4321: owned — session tm-beta (id bbbbbbbb, login beta-login)"));
    assert!(text.contains("a shared login does not prove"), "{text}");
    let json = found.to_json();
    assert_eq!(json["answer"], "owned");
    assert_eq!(json["exit_code"], 11);
    assert_eq!(json["owner"]["session"], "tm-beta");
    assert_eq!(json["owner"]["id"], "bbbbbbbb");
    assert_eq!(json["owner"]["login"], "beta-login");
}

/// Only the session name and id of a comment are printed.
#[test]
fn owner_output_carries_no_control_characters_8250() {
    let claim = format!("{BETA_CLAIM} \u{1b}[31mSECRET");
    let mut world = World::new().says("beta\u{1b}login", &claim);
    world.remote = vec![("fix/4321\u{1b}[2J\u{202e}", sha(5))];
    let text = world.check().to_text();
    assert!(!text.contains("SECRET"), "{text}");
    assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text:?}");
}

#[test]
fn cli_parses_issue_owner_8250() {
    use crate::cli::{Cli, Command, IssueCmd};
    use clap::Parser as _;
    let cli = Cli::try_parse_from(["tm", "issue", "owner", "4321", "--json"]).expect("parses");
    match cli.command {
        Some(Command::Issue {
            cmd: IssueCmd::Owner { issue, json },
            ..
        }) => assert_eq!((issue, json), (4321, true)),
        other => panic!("expected issue owner, got {other:?}"),
    }
}

/// The command writes nothing: every call it makes is on a read-only list.
#[test]
fn owner_makes_read_only_calls_8250() {
    let world = every_read();
    world.check();
    for call in world.calls.borrow().iter() {
        let read = [
            "gh api repos/{owner}/{repo}/issues/4321",
            "gh api --paginate repos/",
            "gh api user --jq",
            "gh pr list ",
            "git ls-remote ",
            "git for-each-ref ",
            "git rev-parse ",
            "git worktree list ",
            "git log ",
            "git merge-base ",
        ];
        assert!(read.iter().any(|r| call.starts_with(r)), "{call}");
    }
    assert!(world.writes.borrow().is_empty());
}

// ── stop 1: the claim step ───────────────────────────────────────────────

const START: &str = "status:in-progress";

/// REGRESSION (#8250): red without the claim step, which moved the label.
#[test]
fn claim_refuses_an_owned_issue_and_posts_nothing_8250() {
    let world = World::new().says("beta-login", BETA_CLAIM);
    let error = world.transition(START).expect_err("refused").to_string();
    assert!(error.contains("tm-beta"), "{error}");
    assert!(world.writes.borrow().is_empty());
}

#[test]
fn claim_refuses_an_unclear_issue_and_posts_nothing_8250() {
    let mut world = World::new();
    world.overrides = vec![("ls-remote", output(false, ""))];
    world.transition(START).expect_err("refused");
    assert!(world.writes.borrow().is_empty());
}

#[test]
fn claim_posts_reads_again_and_then_moves_the_state_8250() {
    let world = World::new();
    world.transition(START).expect("claimed");
    let writes = world.writes.borrow();
    assert!(
        writes[0].starts_with("Claimed by session tm-alpha (id aaaaaaaa), ")
            && writes[0].ends_with(" — the parser fix"),
        "{writes:?}"
    );
    assert_eq!(writes[1], "label status:in-progress");
    assert_eq!(world.answer(), Answer::Mine);
}

#[test]
fn claim_of_a_held_issue_posts_no_second_claim_8250() {
    let world = World::new().says("alice", MY_CLAIM);
    world.transition(START).expect("goes on");
    assert_eq!(world.writes.borrow()[0], "label status:in-progress");
}

#[path = "claim_tests.rs"]
mod claim_step;
