//! `tm pr queue-check --batch` (#14240). The selection tests use recorded
//! facts; the `git_*` and `run_*` tests use throwaway local repositories. No
//! test needs a network.

mod build;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::super::{GhRun, GhRunner};
use super::select::{CAP, GATE_SCRIPTS, Merged, Reason, Repo, Selection, select};
use super::{facts, input, replay, replay_report, report, trial::Scratch};
use crate::cli::PrQueueCheckArgs;

const REQUIRED: [&str; 2] = ["CI gate", "Clippy"];

/// A stand-in sha for PR `n`.
fn sha(n: u64) -> String {
    format!("{n:040x}")
}

/// A PR past every gate at `head`: rung 3, APPROVE at the head, green checks.
fn good(n: u64, head: &str) -> Value {
    json!({
        "number": n, "state": "OPEN", "headRefOid": head, "baseRefName": "main",
        "labels": [{"name": "rung:3"}], "reviewDecision": "", "mergeCommit": null,
        "statusCheckRollup": [run("CI gate", "SUCCESS"), run("Clippy", "SUCCESS")],
        "comments": [comment("APPROVE", head)], "reviews": []
    })
}

/// A check run; an empty `conclusion` is a run still in progress.
fn run(name: &str, conclusion: &str) -> Value {
    let status = if conclusion.is_empty() {
        "IN_PROGRESS"
    } else {
        "COMPLETED"
    };
    json!({"__typename": "CheckRun", "name": name, "status": status, "conclusion": conclusion})
}

fn comment(verdict: &str, pin: &str) -> Value {
    json!({"authorAssociation": "OWNER", "createdAt": "2026-12-01T00:00:00Z", "url": "u",
           "body": format!("## Verdict: {verdict}, pinned to {pin}")})
}

fn review(login: &str, state: &str, at: &str) -> Value {
    json!({"author": {"login": login}, "authorAssociation": "MEMBER", "body": "", "state": state,
           "submittedAt": at, "commit": {"oid": sha(9)}, "id": "r"})
}

/// A `gh` that answers from recorded facts and logs every call.
struct Gh {
    base_sha: String,
    prs: BTreeMap<u64, Value>,
    /// The checks of a commit, when they differ from the ones in the PR view.
    checks: BTreeMap<String, Value>,
    /// Overrides in the GraphQL reads: (PR, JSON pointer, value).
    counts: Vec<(u64, &'static str, Value)>,
    /// Calls whose argv contains this text fail.
    fail: Option<&'static str>,
    seen: RefCell<Vec<Vec<String>>>,
}

impl Gh {
    fn new(prs: impl IntoIterator<Item = Value>) -> Self {
        let prs = prs.into_iter();
        Self {
            base_sha: sha(0xba5e),
            prs: prs
                .map(|v| (v["number"].as_u64().expect("number"), v))
                .collect(),
            checks: BTreeMap::new(),
            counts: Vec::new(),
            fail: None,
            seen: RefCell::new(Vec::new()),
        }
    }

    fn count_read(&self, n: u64) -> Value {
        let v = &self.prs[&n];
        let len = |k: &str| json!({"totalCount": v[k].as_array().map_or(0, Vec::len)});
        let mut out = json!({"data": {"repository": {"pullRequest": {
            "headRefOid": v["headRefOid"], "labels": len("labels"), "comments": len("comments"),
            "reviews": len("reviews"), "commits": {"nodes": [{"commit": {
                "oid": v["headRefOid"],
                "statusCheckRollup": {"contexts": len("statusCheckRollup")}}}]}}}}});
        self.patch(n, &mut out);
        out
    }

    fn patch(&self, n: u64, out: &mut Value) {
        for (_, path, value) in self.counts.iter().filter(|c| c.0 == n) {
            if let Some(slot) = out.pointer_mut(path) {
                *slot = value.clone();
            }
        }
    }

    /// The checks of commit `oid`, one per page, from entry `at` on.
    fn checks_read(&self, oid: &str, at: usize) -> Value {
        let on = self.prs.iter().find(|(_, v)| v["headRefOid"] == oid);
        let (n, view) = on.expect("a known head");
        let all = self.checks.get(oid).unwrap_or(&view["statusCheckRollup"]);
        let all = all.as_array().cloned().unwrap_or_default();
        let nodes: Vec<&Value> = all.iter().skip(at).take(1).collect();
        let mut out = json!({"data": {"repository": {"object": {
            "oid": oid, "statusCheckRollup": {"contexts": {
                "totalCount": all.len(), "nodes": nodes,
                "pageInfo": {"hasNextPage": at + 1 < all.len(),
                             "endCursor": (at + 1).to_string()}}}}}}});
        self.patch(*n, &mut out);
        out
    }
}

impl GhRunner for Gh {
    fn run(&self, args: &[String]) -> anyhow::Result<GhRun> {
        self.seen.borrow_mut().push(args.to_vec());
        let joined = args.join(" ");
        let failed = self.fail.is_some_and(|f| joined.contains(f));
        let stdout = if joined.contains("/protection") {
            REQUIRED.join("\n")
        } else if joined.contains("git/ref/heads/main") {
            self.base_sha.clone()
        } else if joined.contains("object(oid") {
            let var = |k: &str| args.iter().find_map(|a| a.strip_prefix(k));
            let at = var("after=").map_or(Ok(0), str::parse)?;
            self.checks_read(var("oid=").expect("a commit"), at)
                .to_string()
        } else if joined.starts_with("api graphql") {
            let n = args.last().and_then(|a| a.strip_prefix("number="));
            let n = n.expect("the number is last").parse()?;
            self.count_read(n).to_string()
        } else if joined.starts_with("repo view") {
            "o/r".to_string()
        } else if joined.starts_with("pr view") {
            self.prs[&args[2].parse::<u64>()?].to_string()
        } else {
            anyhow::bail!("no route for `gh {joined}`");
        };
        Ok(GhRun {
            success: !failed,
            stdout: if failed { String::new() } else { stdout },
            stderr: "HTTP 502".to_string(),
        })
    }
}

/// A repository as the selection sees it: which heads conflict, what each head
/// changes. A tip is the text of everything merged into it.
#[derive(Default)]
struct FakeRepo {
    conflicts: Vec<(u64, u64)>,
    paths: BTreeMap<u64, &'static str>,
    broken: bool,
}

impl Repo for FakeRepo {
    fn changed_paths(&self, head: &str) -> anyhow::Result<Vec<String>> {
        let hit = self.paths.iter().find(|(n, _)| sha(**n) == head);
        Ok(vec![hit.map_or("src/lib.rs", |(_, p)| *p).to_string()])
    }

    fn trial(&self, onto: &str, head: &str) -> anyhow::Result<Merged> {
        anyhow::ensure!(!self.broken, "git broke");
        let clash = |a: u64, b: u64| sha(a) == head && onto.contains(&sha(b));
        if self
            .conflicts
            .iter()
            .any(|(a, b)| clash(*a, *b) || clash(*b, *a))
        {
            return Ok(Merged::Conflict(vec!["src/lib.rs".to_string()]));
        }
        Ok(Merged::Clean {
            commit: format!("{onto}+{head}"),
            tree: format!("tree {head}"),
        })
    }
}

/// An input entry for PR `n` at [`sha`]`(n)` with `extra` keys.
fn entry(n: u64, extra: Value) -> Value {
    let mut v = json!({"number": n, "head": sha(n)});
    for (k, x) in extra.as_object().expect("an object") {
        v[k] = x.clone();
    }
    v
}

fn file(entries: &[Value]) -> String {
    json!({ "prs": entries }).to_string()
}

/// Read, judge and select, as `report` does, over a [`FakeRepo`].
fn choose(gh: &Gh, entries: &[Value], landed: &[u64], repo: &FakeRepo) -> Selection {
    let required = REQUIRED.map(str::to_string);
    let prs = input::parse(&file(entries))
        .expect("valid input")
        .iter()
        .map(|(n, e)| {
            let f = facts::read(gh, "o/r", *n).expect("complete facts");
            (*n, facts::judge(e, &f, &required, "main").expect("judged"))
        })
        .collect();
    let landed: BTreeSet<u64> = landed.iter().copied().collect();
    select(&prs, &landed, &gh.base_sha, repo).expect("selected")
}

/// [`choose`] over PRs that pass every gate of their own.
fn choose_good(entries: &[Value], landed: &[u64], repo: &FakeRepo) -> Selection {
    let numbers = entries
        .iter()
        .map(|e| e["number"].as_u64().expect("number"));
    choose(
        &Gh::new(numbers.map(|n| good(n, &sha(n)))),
        entries,
        landed,
        repo,
    )
}

/// The reason per excluded PR.
fn reasons(s: &Selection) -> Vec<(u64, Reason)> {
    s.excluded.iter().map(|(n, e)| (*n, e.reason)).collect()
}

/// The only reason for PR 1 after `edit` changed its recorded facts.
fn reason_after(edit: impl FnOnce(&mut Value)) -> Option<Reason> {
    let mut v = good(1, &sha(1));
    edit(&mut v);
    let s = choose(
        &Gh::new([v]),
        &[entry(1, json!({}))],
        &[],
        &FakeRepo::default(),
    );
    assert_eq!(s.members.len() + s.excluded.len(), 1);
    reasons(&s).first().map(|r| r.1)
}

// ── reasons a PR has on its own ──────────────────────────────────────────

#[test]
fn reason_a_good_pr_is_admitted() {
    assert_eq!(reason_after(|_| {}), None);
}

#[test]
fn reason_not_pushed() {
    assert_eq!(
        reason_after(|v| v["state"] = json!("CLOSED")),
        Some(Reason::NotPushed)
    );
    // Everything holds at the live head, which is not the scanned one.
    assert_eq!(
        reason_after(|v| *v = good(1, &sha(77))),
        Some(Reason::NotPushed)
    );
}

#[test]
fn reason_hold_label() {
    let hold = |v: &mut Value| v["labels"] = json!([{"name": "rung:3"}, {"name": "do-not-merge"}]);
    assert_eq!(reason_after(hold), Some(Reason::HoldLabel));
}

#[test]
fn reason_changes_requested() {
    assert_eq!(
        reason_after(|v| v["reviewDecision"] = json!("CHANGES_REQUESTED")),
        Some(Reason::ChangesRequested)
    );
    // GitHub reports no decision when the base branch requires no review.
    let asked = review("a", "CHANGES_REQUESTED", "2026-12-01T00:00:00Z");
    let cleared = review("a", "APPROVED", "2026-12-02T00:00:00Z");
    let other = review("b", "APPROVED", "2026-12-02T00:00:00Z");
    assert_eq!(
        reason_after(|v| v["reviews"] = json!([asked, other])),
        Some(Reason::ChangesRequested)
    );
    assert_eq!(
        reason_after(|v| v["reviews"] = json!([asked, cleared])),
        None
    );
}

/// A reviewer with no role on the repository excludes the PR too, although
/// GitHub leaves `reviewDecision` empty.
#[test]
fn reason_changes_requested_by_any_reviewer() {
    for role in ["NONE", "CONTRIBUTOR", "FIRST_TIME_CONTRIBUTOR"] {
        let mut asked = review("a", "CHANGES_REQUESTED", "2026-12-01T00:00:00Z");
        asked["authorAssociation"] = json!(role);
        assert_eq!(
            reason_after(|v| v["reviews"] = json!([asked])),
            Some(Reason::ChangesRequested),
            "{role}"
        );
    }
}

#[test]
fn reason_critic_block() {
    assert_eq!(
        reason_after(|v| v["comments"] = json!([comment("BLOCK", &sha(1))])),
        Some(Reason::CriticBlock)
    );
    // A BLOCK on an earlier commit stays open until a later verdict.
    assert_eq!(
        reason_after(|v| v["comments"] = json!([comment("BLOCK", &sha(77))])),
        Some(Reason::CriticBlock)
    );
}

#[test]
fn reason_warn_needs_the_no_open_high_line() {
    for (extra, want) in [
        (json!({}), vec![(1, Reason::CriticBlock)]),
        (
            json!({"no_open_high": false}),
            vec![(1, Reason::CriticBlock)],
        ),
        (json!({"no_open_high": true}), vec![]),
    ] {
        let mut v = good(1, &sha(1));
        v["comments"] = json!([comment("WARN", &sha(1))]);
        let s = choose(&Gh::new([v]), &[entry(1, extra)], &[], &FakeRepo::default());
        assert_eq!(reasons(&s), want);
    }
}

#[test]
fn reason_no_verdict() {
    assert_eq!(
        reason_after(|v| v["comments"] = json!([])),
        Some(Reason::NoVerdict)
    );
    // An APPROVE on an older commit counts as absent.
    assert_eq!(
        reason_after(|v| v["comments"] = json!([comment("APPROVE", &sha(77))])),
        Some(Reason::NoVerdict)
    );
}

#[test]
fn reason_no_rung() {
    assert_eq!(
        reason_after(|v| v["labels"] = json!([])),
        Some(Reason::NoRung)
    );
    let two = json!([{"name": "rung:3"}, {"name": "rung:5"}]);
    assert_eq!(reason_after(|v| v["labels"] = two), Some(Reason::NoRung));
}

#[test]
fn reason_red_pending_and_missing_are_separate() {
    let green = run("CI gate", "SUCCESS");
    for (second, want) in [
        (Some(run("Clippy", "FAILURE")), Reason::Red),
        (Some(run("Clippy", "SKIPPED")), Reason::Red),
        (Some(run("Clippy", "")), Reason::Pending),
        (None, Reason::Missing),
    ] {
        let mut checks = vec![green.clone()];
        checks.extend(second);
        assert_eq!(
            reason_after(|v| v["statusCheckRollup"] = json!(checks)),
            Some(want)
        );
    }
}

/// Every reason that only the input file can set, and the refusal to set one
/// the command decides itself.
#[test]
fn reason_by_hand() {
    for r in Reason::BY_HAND {
        let e = [entry(1, json!({"exclude": r.word()}))];
        let s = choose_good(&e, &[], &FakeRepo::default());
        assert_eq!(reasons(&s), [(1, r)]);
    }
    assert!(input::parse(&file(&[entry(1, json!({"exclude": "red"}))])).is_err());
}

#[test]
fn the_first_reason_in_the_table_wins() {
    // Hold label beats no verdict beats red.
    let all = |v: &mut Value| {
        v["labels"] = json!([{"name": "hold"}]);
        v["comments"] = json!([]);
        v["statusCheckRollup"] = json!([run("CI gate", "FAILURE")]);
    };
    assert_eq!(reason_after(all), Some(Reason::HoldLabel));
    // A real conflict beats `local check failed`; `owed check too late` beats both.
    let repo = FakeRepo {
        conflicts: vec![(1, 2), (1, 3)],
        ..FakeRepo::default()
    };
    let s = choose_good(
        &[
            entry(1, json!({})),
            entry(2, json!({"exclude": "local check failed"})),
            entry(3, json!({"exclude": "owed check too late"})),
            entry(
                4,
                json!({"exclude": "local check failed", "merge_after": 2}),
            ),
        ],
        &[],
        &repo,
    );
    assert_eq!(
        reasons(&s),
        [
            (2, Reason::TextConflict),
            (3, Reason::OwedCheck),
            (4, Reason::MergeAfter)
        ]
    );
}

#[test]
fn reason_words_match_the_json_names() {
    for r in Reason::BY_HAND.into_iter().chain([
        Reason::NotPushed,
        Reason::HoldLabel,
        Reason::ChangesRequested,
        Reason::NoVerdict,
        Reason::NoRung,
        Reason::Red,
        Reason::Pending,
        Reason::Missing,
        Reason::MergeAfter,
        Reason::SizeCap,
    ]) {
        assert_eq!(json!(r), json!(r.word()));
    }
}

// ── order, pairs, cycles, cap ────────────────────────────────────────────

#[test]
fn order_lower_number_first_and_merge_after_before_it() {
    let s = choose_good(
        &[
            entry(9, json!({})),
            entry(2, json!({"merge_after": 9})),
            entry(5, json!({})),
        ],
        &[],
        &FakeRepo::default(),
    );
    assert_eq!(s.members, [5, 9, 2]);
}

#[test]
fn order_merge_after_a_pr_on_main() {
    let e = [entry(2, json!({"merge_after": 40}))];
    let repo = FakeRepo::default();
    assert_eq!(choose_good(&e, &[40], &repo).members, [2]);
    let out = choose_good(&e, &[], &repo);
    assert_eq!(reasons(&out), [(2, Reason::MergeAfter)]);
}

#[test]
fn order_gate_scripts_go_last_but_after_merge_after() {
    let repo = FakeRepo {
        paths: BTreeMap::from([(1, "scripts/select-test-crates.sh")]),
        ..FakeRepo::default()
    };
    let s = choose_good(
        &[
            entry(1, json!({})),
            entry(2, json!({"merge_after": 1})),
            entry(3, json!({})),
        ],
        &[],
        &repo,
    );
    assert_eq!(s.members, [3, 1, 2]);
}

/// The copied list must not drift from the one the gate itself uses.
#[test]
fn gate_scripts_match_gate_plan() {
    let plan = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/lib/gate_plan.py");
    let text = std::fs::read_to_string(plan).expect("gate_plan.py");
    let mut listed = Vec::new();
    for name in ["SELECTOR_FILES = (", "GATE_FILES = ("] {
        let at = text.find(name).expect("the list") + name.len();
        let body = text[at..].split(')').next().expect("its end");
        listed.extend(body.split('"').skip(1).step_by(2).map(str::to_string));
    }
    assert_eq!(listed, GATE_SCRIPTS);
}

#[test]
fn order_merge_after_an_excluded_pr_is_not_met() {
    let repo = FakeRepo {
        conflicts: vec![(1, 2)],
        ..FakeRepo::default()
    };
    let s = choose_good(
        &[
            entry(1, json!({})),
            entry(2, json!({})),
            entry(3, json!({"merge_after": 2})),
        ],
        &[],
        &repo,
    );
    assert_eq!(s.members, [1]);
    assert_eq!(
        reasons(&s),
        [(2, Reason::TextConflict), (3, Reason::MergeAfter)]
    );
}

#[test]
fn pair_stands_together_at_its_lower_number() {
    let s = choose_good(
        &[
            entry(3, json!({"pair": 9, "merge_after": 9})),
            entry(9, json!({"pair": 3})),
            entry(5, json!({})),
            entry(1, json!({})),
        ],
        &[],
        &FakeRepo::default(),
    );
    assert_eq!(s.members, [1, 9, 3, 5]);
}

/// Pair 3 + 9 fails only at 9, after 3 merged clean. 5 conflicts with 3 and
/// must still be admitted, since 3 is out.
#[test]
fn pair_with_one_partner_out_leaves_no_trace() {
    let repo = FakeRepo {
        conflicts: vec![(9, 1), (5, 3)],
        ..FakeRepo::default()
    };
    let s = choose_good(
        &[
            entry(1, json!({})),
            entry(3, json!({"pair": 9})),
            entry(5, json!({})),
            entry(9, json!({"pair": 3})),
        ],
        &[],
        &repo,
    );
    assert_eq!(s.members, [1, 5]);
    assert_eq!(
        reasons(&s),
        [(3, Reason::MergeAfter), (9, Reason::TextConflict)]
    );
    // The same for a partner that is out by its own facts.
    let mut held = good(9, &sha(9));
    held["labels"] = json!([]);
    let gh = Gh::new([good(3, &sha(3)), held]);
    let e = [entry(3, json!({"pair": 9})), entry(9, json!({"pair": 3}))];
    let s = choose(&gh, &e, &[], &FakeRepo::default());
    assert_eq!(reasons(&s), [(3, Reason::MergeAfter), (9, Reason::NoRung)]);
}

#[test]
fn cycle_is_excluded_and_named() {
    let s = choose_good(
        &[
            entry(1, json!({"merge_after": 2})),
            entry(2, json!({"merge_after": 1})),
            entry(3, json!({"merge_after": 1})),
            entry(4, json!({})),
        ],
        &[],
        &FakeRepo::default(),
    );
    assert_eq!(s.members, [4]);
    for n in [1, 2, 3] {
        assert_eq!(s.excluded[&n].reason, Reason::MergeAfter);
    }
    assert_eq!(s.excluded[&1].detail, "merge-after cycle: #1, #2");
    assert!(s.excluded[&3].detail.starts_with("waits for #1"));
}

#[test]
fn cycle_through_a_pair_is_excluded() {
    let both = [
        entry(1, json!({"pair": 2, "merge_after": 2})),
        entry(2, json!({"pair": 1, "merge_after": 1})),
    ];
    let s = choose_good(&both, &[], &FakeRepo::default());
    assert!(s.members.is_empty());
    assert_eq!(s.excluded.len(), 2);
}

#[test]
fn size_cap_excludes_the_ninth() {
    let mut e: Vec<Value> = (1..=9).map(|n| entry(n, json!({}))).collect();
    let s = choose_good(&e, &[], &FakeRepo::default());
    assert_eq!(s.members, (1..=CAP as u64).collect::<Vec<_>>());
    assert_eq!(reasons(&s), [(9, Reason::SizeCap)]);
    // A pair that would be members 8 and 9 stays out as a whole.
    e[7] = entry(8, json!({"pair": 9}));
    e[8] = entry(9, json!({"pair": 8}));
    let s = choose_good(&e, &[], &FakeRepo::default());
    assert_eq!(s.members.len(), 7);
    assert_eq!(reasons(&s), [(8, Reason::SizeCap), (9, Reason::SizeCap)]);
}

// ── incomplete reads ─────────────────────────────────────────────────────

#[test]
fn input_refuses_every_malformed_file() {
    let whole = file(&[entry(1, json!({})), entry(2, json!({}))]);
    let mut bad = vec![
        String::new(),
        whole[..whole.len() - 2].to_string(),
        r#"{"prs": []}"#.to_string(),
        file(&[entry(1, json!({"merge-after": 2}))]),
        file(&[entry(1, json!({"head": "0a400b509d"}))]),
        file(&[entry(1, json!({"head": "A".repeat(40)}))]),
        file(&[entry(1, json!({})), entry(1, json!({}))]),
        file(&[entry(1, json!({"merge_after": 1}))]),
        file(&[entry(1, json!({"pair": 1}))]),
        file(&[entry(1, json!({"pair": 2})), entry(2, json!({}))]),
        file(&[entry(1, json!({"exclude": "because"}))]),
    ];
    bad.push(format!(
        r#"{{"prs": [{{"number": 1, "number": 2, "head": "{}"}}]}}"#,
        sha(1)
    ));
    bad.push(whole.replacen('{', r#"{"note": 1, "#, 1));
    for text in bad {
        assert!(input::parse(&text).is_err(), "{text}");
    }
}

#[test]
fn input_accepts_the_help_example() {
    use clap::CommandFactory as _;
    let cli = crate::cli::Cli::command();
    let verb = cli
        .find_subcommand("pr")
        .and_then(|c| c.find_subcommand("queue-check"))
        .expect("the verb");
    // Not the rendered help, which wraps lines to the terminal.
    let help = verb.get_long_about().expect("a long help").to_string();
    let from = help.find(r#"{"prs""#).expect("the example");
    let to = help[from..].find("]}").expect("its end") + from + 2;
    let got = input::parse(&help[from..to]).expect("the example parses");
    assert_eq!(got.len(), 5);
    for r in Reason::BY_HAND {
        assert!(help.contains(r.word()), "{}", r.word());
    }
}

#[test]
fn facts_a_failed_read_is_an_error() {
    for fail in ["pr view", "graphql"] {
        let mut gh = Gh::new([good(1, &sha(1))]);
        gh.fail = Some(fail);
        assert!(facts::read(&gh, "o/r", 1).is_err(), "{fail}");
    }
    let mut gh = Gh::new([good(1, &sha(1))]);
    gh.fail = Some("pr view");
    assert!(facts::read_landing(&gh, "o/r", 1).is_err());
}

#[test]
fn facts_a_missing_field_is_an_error() {
    let whole = good(1, &sha(1));
    let keys = whole.as_object().expect("an object").keys();
    // The checks come from their own read, covered by the entries below.
    for key in keys.filter(|k| *k != "statusCheckRollup") {
        let mut v = whole.clone();
        v.as_object_mut().expect("an object").remove(key);
        let gh = Gh::new([]);
        let gh = Gh {
            prs: BTreeMap::from([(1, v)]),
            ..gh
        };
        assert!(facts::read(&gh, "o/r", 1).is_err(), "{key}");
    }
    for (list, key) in [
        ("comments", "authorAssociation"),
        ("comments", "body"),
        ("comments", "createdAt"),
        ("statusCheckRollup", "name"),
        ("statusCheckRollup", "status"),
        ("statusCheckRollup", "conclusion"),
    ] {
        let mut v = whole.clone();
        let item = v[list][0].as_object_mut().expect("an entry");
        item.remove(key);
        assert!(
            facts::read(&Gh::new([v]), "o/r", 1).is_err(),
            "{list}.{key}"
        );
    }
}

const PR: &str = "/data/repository/pullRequest";

#[test]
fn facts_a_truncated_list_is_an_error() {
    for path in [
        "/data/repository/pullRequest/labels/totalCount",
        "/data/repository/pullRequest/comments/totalCount",
        "/data/repository/pullRequest/reviews/totalCount",
        "/data/repository/object/statusCheckRollup/contexts/totalCount",
    ] {
        let mut gh = Gh::new([good(1, &sha(1))]);
        gh.counts = vec![(1, path, json!(101))];
        let err = facts::read(&gh, "o/r", 1).expect_err(path);
        assert!(format!("{err:#}").contains("of 101"), "{err:#}");
    }
    let mut gh = Gh::new([good(1, &sha(1))]);
    for path in [
        PR,
        "/data/repository/object",
        "/data/repository/object/statusCheckRollup/contexts/nodes",
        "/data/repository/object/statusCheckRollup/contexts/pageInfo/hasNextPage",
    ] {
        gh.counts = vec![(1, path, Value::Null)];
        assert!(facts::read(&gh, "o/r", 1).is_err(), "{path}");
    }
}

#[test]
fn facts_reads_every_page_of_checks() {
    // The fake serves one check per page, and only the last one is red.
    let mut v = good(1, &sha(1));
    v["statusCheckRollup"] = json!([run("CI gate", "SUCCESS"), run("Clippy", "FAILURE")]);
    let gh = Gh::new([v]);
    let s = choose(&gh, &[entry(1, json!({}))], &[], &FakeRepo::default());
    assert_eq!(reasons(&s), [(1, Reason::Red)]);
    let calls = gh.seen.borrow();
    let pages = calls.iter().filter(|c| c.join(" ").contains("object(oid"));
    assert_eq!(pages.count(), 2);
}

#[test]
fn facts_a_head_that_moves_is_an_error() {
    let mut gh = Gh::new([good(1, &sha(1))]);
    gh.counts = vec![(1, "/data/repository/pullRequest/headRefOid", json!(sha(2)))];
    let err = facts::read(&gh, "o/r", 1).expect_err("moved");
    assert!(format!("{err:#}").contains("moved"), "{err:#}");
}

/// A push during the first read: the PR view still carries the older commit's
/// green checks, and the scanned commit has the same number of checks.
#[test]
fn facts_checks_come_from_the_scanned_commit() {
    for (real, want) in [
        (
            json!([run("CI gate", "SUCCESS"), run("Clippy", "FAILURE")]),
            Reason::Red,
        ),
        (
            json!([run("CI gate", ""), run("Clippy", "")]),
            Reason::Pending,
        ),
        (
            json!([run("Other", "SUCCESS"), run("More", "SUCCESS")]),
            Reason::Missing,
        ),
    ] {
        let mut gh = Gh::new([good(1, &sha(1))]);
        gh.checks.insert(sha(1), real);
        let s = choose(&gh, &[entry(1, json!({}))], &[], &FakeRepo::default());
        assert_eq!(reasons(&s), [(1, want)]);
    }
    // An answer about another commit is an error, not an exclusion.
    let mut gh = Gh::new([good(1, &sha(1))]);
    gh.counts = vec![(1, "/data/repository/object/oid", json!(sha(77)))];
    assert!(facts::read(&gh, "o/r", 1).is_err());
}

#[test]
fn select_a_git_failure_is_an_error() {
    let gh = Gh::new([good(1, &sha(1))]);
    let entries = input::parse(&file(&[entry(1, json!({}))])).expect("valid");
    let f = facts::read(&gh, "o/r", 1).expect("facts");
    let required = REQUIRED.map(str::to_string);
    let c = facts::judge(&entries[&1], &f, &required, "main").expect("judged");
    let repo = FakeRepo {
        broken: true,
        ..FakeRepo::default()
    };
    let prs = BTreeMap::from([(1, c)]);
    assert!(select(&prs, &BTreeSet::new(), "base", &repo).is_err());
}

// ── real git, local only ─────────────────────────────────────────────────

/// An `origin` with three branches and a clone that lacks them.
struct Repos {
    _dir: tempfile::TempDir,
    checkout: PathBuf,
    main: String,
    old_main: String,
    /// Heads of `one`, `two` (conflicts with `one`) and `gate`.
    heads: [String; 3],
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = trusty_common::git::command();
    trusty_common::git::remove_redirects(&mut cmd);
    let out = cmd
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@localhost",
            "-c",
            "commit.gpgsign=false",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout)
        .expect("utf-8")
        .trim()
        .to_string()
}

fn commit(dir: &Path, path: &str, text: &str) -> String {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().expect("a parent")).expect("mkdir");
    std::fs::write(full, text).expect("write");
    git(dir, &["add", path]);
    git(dir, &["commit", "-qm", path]);
    git(dir, &["rev-parse", "HEAD"])
}

fn repos() -> Repos {
    let dir = tempfile::tempdir().expect("tempdir");
    let origin = dir.path().join("origin");
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&origin).expect("mkdir");
    git(&origin, &["init", "-q", "-b", "main"]);
    let old_main = commit(&origin, "f.txt", "base\n");
    let paths = [origin.display().to_string(), checkout.display().to_string()];
    git(dir.path(), &["clone", "-q", &paths[0], &paths[1]]);
    let heads = [
        ("one", "f.txt", "one\n"),
        ("two", "f.txt", "two\n"),
        ("gate", "scripts/test_gate.py", "x\n"),
    ]
    .map(|(branch, path, text)| {
        git(&origin, &["checkout", "-q", "-b", branch, &old_main]);
        commit(&origin, path, text)
    });
    git(&origin, &["checkout", "-q", "main"]);
    let main = commit(&origin, "g.txt", "later\n");
    Repos {
        _dir: dir,
        checkout,
        main,
        old_main,
        heads,
    }
}

/// Every file under `dir` with its bytes: worktree, refs, index and objects.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).expect("readable") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                todo.push(p.clone());
                out.insert(p, Vec::new());
            } else {
                let bytes = std::fs::read(&p).expect("readable");
                out.insert(p, bytes);
            }
        }
    }
    out
}

#[test]
fn git_trial_merges() {
    let r = repos();
    let [one, two, gate] = &r.heads;
    let s = Scratch::open(&r.checkout, &r.main, &[one, two, gate]).expect("opens");
    let Merged::Clean { commit: tip, .. } = s.trial(&r.main, one).expect("merges") else {
        panic!("`one` is text-clean on main");
    };
    let clash = s.trial(&tip, two).expect("answers");
    assert_eq!(clash, Merged::Conflict(vec!["f.txt".to_string()]));
    // `two` alone is clean: only the merged tip conflicts with it.
    assert!(matches!(
        s.trial(&r.main, two).expect("merges"),
        Merged::Clean { .. }
    ));
    assert!(matches!(
        s.trial(&tip, gate).expect("merges"),
        Merged::Clean { .. }
    ));
}

/// `* merge=union` in the user's attributes file, or in the user's template for
/// a new repository, would merge `two` onto `one` without a conflict. The build
/// merges through the same `Scratch`.
///
/// The variables that name the two files belong to the process, so the test runs
/// itself again with them set.
#[cfg(unix)]
#[test]
fn git_user_attributes_and_templates_do_not_change_a_merge() {
    const AGAIN: &str = "TM_TEST_UNION_ATTRIBUTES";
    if std::env::var_os(AGAIN).is_some() {
        let (r, gh, batch, facts) = recorded_round();
        let live = report(&gh, &args(false), &batch, &r.checkout).expect("runs");
        let replay = replay_report(&args(false), &batch, &facts, &r.checkout).expect("replays");
        for text in [live, replay] {
            assert!(text.contains("text conflict: conflicts in f.txt"), "{text}");
        }
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    for path in ["git/attributes", "template/info/attributes"] {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, "* merge=union\n").expect("write");
    }
    let (_, module) = module_path!().split_once("::").expect("a crate name");
    let name = format!("{module}::git_user_attributes_and_templates_do_not_change_a_merge");
    for (key, value) in [
        ("XDG_CONFIG_HOME", dir.path().to_path_buf()),
        ("GIT_TEMPLATE_DIR", dir.path().join("template")),
    ] {
        let mut again = std::process::Command::new(std::env::current_exe().expect("this test"));
        again.args([name.as_str(), "--exact", "--nocapture"]);
        let out = again
            .env(AGAIN, "1")
            .env(key, value)
            .output()
            .expect("runs");
        let text = String::from_utf8_lossy(&out.stdout);
        // Exactly one test ran, so a wrong name cannot pass.
        let passed = out.status.success() && text.contains("1 passed");
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(passed, "{key}: {text}{errors}");
    }
}

#[test]
fn git_reads_ancestry_and_changed_paths() {
    let r = repos();
    let [one, _, gate] = &r.heads;
    let s = Scratch::open(&r.checkout, &r.main, &[one, gate]).expect("opens");
    assert!(s.is_on_base(&r.old_main).expect("answers"));
    assert!(!s.is_on_base(one).expect("answers"));
    assert!(s.is_on_base(&sha(1)).is_err());
    assert_eq!(
        s.changed_paths(gate).expect("answers"),
        ["scripts/test_gate.py"]
    );
}

#[test]
fn git_a_failed_merge_is_an_error() {
    let r = repos();
    let s = Scratch::open(&r.checkout, &r.main, &[]).expect("opens");
    assert!(s.trial(&r.main, &sha(1)).is_err());
    assert!(s.changed_paths(&sha(1)).is_err());
}

#[test]
fn git_a_commit_that_cannot_be_fetched_is_an_error() {
    let r = repos();
    let before = snapshot(&r.checkout);
    assert!(Scratch::open(&r.checkout, &r.main, &[&sha(1)]).is_err());
    assert_eq!(snapshot(&r.checkout), before);
}

/// `origin` stalls for ever: its `packed-refs` is a pipe nobody writes to. A
/// deadline on this thread stands in for the fixed limit, so the test is short.
#[cfg(unix)]
#[test]
fn git_a_stalled_fetch_ends_and_leaves_no_child() {
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::time::{Duration, Instant};
    use trusty_mpm::core::bounded_proc::with_deadline;

    let r = repos();
    let pipe = r.checkout.with_file_name("origin").join(".git/packed-refs");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.expect("mkfifo runs").success());
    let (checkout, main) = (r.checkout.clone(), r.main.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(3);
        let got = with_deadline(end, || Scratch::open(&checkout, &main, &[]).map(|_| ()));
        let _ = tx.send(got.map_err(|e| format!("{e:#}")));
    });
    let got = rx.recv_timeout(Duration::from_secs(30));
    // Opening the write end succeeds only while a process still has the pipe
    // open to read, and lets such a process go on.
    let held = || {
        let mut open = std::fs::OpenOptions::new();
        let open = open.write(true).custom_flags(libc::O_NONBLOCK).open(&pipe);
        open.is_ok()
    };
    let killed_by = Instant::now() + Duration::from_secs(5);
    let mut left = held();
    while left && Instant::now() < killed_by {
        std::thread::sleep(Duration::from_millis(50));
        left = held();
    }
    let err = got.expect("the fetch must end").expect_err("a stall fails");
    assert!(err.contains("fetch") && err.contains("budget"), "{err}");
    assert!(!left, "a child still reads from origin");
}

#[cfg(unix)]
#[test]
fn gh_a_stalled_call_ends_in_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::os::unix::fs::symlink("/bin/sh", dir.path().join("gh")).expect("link");
    let gh =
        |script: &str| trusty_common::gh::GhCommand::new(["-c", script]).env("PATH", dir.path());
    let limit = std::time::Duration::from_millis(500);
    let started = std::time::Instant::now();
    let err = super::super::run_limited(&gh("/bin/sleep 60"), limit).expect_err("a stall fails");
    assert!(format!("{err:#}").contains("budget"), "{err:#}");
    assert!(started.elapsed().as_secs() < 30);
    let limit = std::time::Duration::from_secs(30);
    let ok = super::super::run_limited(&gh("echo out; exit 3"), limit).expect("it ends");
    assert_eq!((ok.success, ok.stdout.as_str()), (false, "out\n"));
}

/// `--batch` takes a file and refuses a single PR beside it.
#[test]
fn cli_parses_pr_queue_check_batch() {
    use crate::cli::{Cli, Command, PrCmd};
    use clap::Parser as _;
    let base = ["trusty-mpm", "pr", "queue-check", "--batch", "b.json"];
    let cli = Cli::try_parse_from(base).expect("parses");
    let Some(Command::Pr {
        cmd: PrCmd::QueueCheck(args),
    }) = cli.command
    else {
        panic!("expected pr queue-check");
    };
    assert_eq!(args.batch, Some(PathBuf::from("b.json")));
    assert!(Cli::try_parse_from(base.into_iter().chain(["42"])).is_err());
}

// ── the whole command ────────────────────────────────────────────────────

fn args(json: bool) -> PrQueueCheckArgs {
    PrQueueCheckArgs {
        pr: None,
        base: "main".to_string(),
        repo: Some("o/r".to_string()),
        json,
        batch: None,
        replay: None,
    }
}

/// PRs 1, 2, 3 at the fixture's heads, with 1 merged after 40, which is on main.
fn fixture(r: &Repos) -> (Gh, PathBuf) {
    let heads = r.heads.iter().zip(1u64..);
    let mut prs: Vec<Value> = heads.clone().map(|(h, n)| good(n, h)).collect();
    let mut landed = good(40, &sha(40));
    landed["state"] = json!("MERGED");
    landed["mergeCommit"] = json!({"oid": r.old_main});
    prs.push(landed);
    let mut gh = Gh::new(prs);
    gh.base_sha = r.main.clone();
    let mut entries: Vec<Value> = heads
        .map(|(h, n)| json!({"number": n, "head": h}))
        .collect();
    entries[0]["merge_after"] = json!(40);
    entries.reverse();
    let path = r.checkout.with_file_name("batch.json");
    std::fs::write(&path, file(&entries)).expect("write");
    (gh, path)
}

/// The trees `git merge` itself gives for `one`, then `gate`, on main.
fn merged_trees(r: &Repos) -> [String; 2] {
    let origin = r.checkout.with_file_name("origin");
    git(&origin, &["checkout", "-q", "--detach", "main"]);
    let [one, _, gate] = &r.heads;
    let trees = [one, gate].map(|head| {
        git(&origin, &["merge", "-q", "--no-ff", "-m", "merge", head]);
        git(&origin, &["rev-parse", "HEAD^{tree}"])
    });
    git(&origin, &["checkout", "-q", "main"]);
    trees
}

#[test]
fn run_prints_the_same_bytes_and_changes_nothing() {
    let r = repos();
    let (gh, path) = fixture(&r);
    let before = snapshot(&r.checkout);
    let text = report(&gh, &args(false), &path, &r.checkout).expect("runs");
    let [one, two, gate] = &r.heads;
    let [tree_1, tree_2] = merged_trees(&r);
    assert_eq!(
        text,
        format!(
            "mode live\nbase main {}\nbatch: 2 PR(s)\n1 #1 {one} tree {tree_1}\n\
             2 #3 {gate} tree {tree_2}\nexcluded: 1 PR(s)\n\
             #2 {two} text conflict: conflicts in f.txt\n",
            r.main
        )
    );
    let json = report(&gh, &args(true), &path, &r.checkout).expect("runs");
    let v: Value = serde_json::from_str(&json).expect("one JSON object");
    assert_eq!(v["base_sha"], json!(r.main));
    assert_eq!(v["mode"], json!("live"));
    assert_eq!(v["members"][0]["tree"], json!(tree_1));
    assert_eq!(v["members"][1]["tree"], json!(tree_2));
    assert_eq!(v["members"][1]["position"], json!(2));
    assert_eq!(v["members"][1]["number"], json!(3));
    assert_eq!(v["excluded"][0]["head"], json!(two));
    assert_eq!(v["excluded"][0]["reason"], json!("text conflict"));
    for (as_json, want) in [(false, &text), (true, &json)] {
        let again = report(&gh, &args(as_json), &path, &r.checkout).expect("runs");
        assert_eq!(&again, want);
    }
    assert_eq!(snapshot(&r.checkout), before);
}

/// Every `gh` call is a read: `pr view`, a GET, or a GraphQL query.
#[test]
fn run_makes_no_github_write_call() {
    let r = repos();
    let (gh, path) = fixture(&r);
    report(&gh, &args(false), &path, &r.checkout).expect("runs");
    let seen = gh.seen.borrow();
    assert!(seen.len() > 6, "{seen:?}");
    for call in seen.iter() {
        let read = match call[..2].join(" ").as_str() {
            "pr view" => true,
            "api graphql" => call[3].starts_with("query=query("),
            _ => call[0] == "api" && call[2] == "--jq" && call.len() == 4,
        };
        assert!(read, "{call:?}");
    }
}

/// A failure of the input file, of any GitHub read or of git gives an error,
/// so no list, and leaves the checkout as it was.
#[test]
fn run_each_read_failure_gives_no_list() {
    let r = repos();
    let before = snapshot(&r.checkout);
    for fail in [
        "/protection",
        "git/ref/heads",
        "pr view 2",
        "number=3",
        "oid=",
        "pr view 40",
    ] {
        let (mut gh, path) = fixture(&r);
        gh.fail = Some(fail);
        assert!(
            report(&gh, &args(false), &path, &r.checkout).is_err(),
            "{fail}"
        );
    }
    let (gh, path) = fixture(&r);
    let absent = path.with_file_name("absent.json");
    assert!(report(&gh, &args(false), &absent, &r.checkout).is_err());
    std::fs::write(&path, r#"{"prs": [{"number": 1"#).expect("write");
    assert!(report(&gh, &args(false), &path, &r.checkout).is_err());
    // git: the base commit GitHub names does not exist at `origin`.
    let (mut gh, path) = fixture(&r);
    gh.base_sha = sha(5);
    assert!(report(&gh, &args(false), &path, &r.checkout).is_err());
    assert_eq!(snapshot(&r.checkout), before);
}

// ── a past round from recorded facts ─────────────────────────────────────

/// `value` as a recorded fact.
fn fact(value: impl Into<Value>) -> Value {
    json!({"value": value.into(), "source": "a test"})
}

/// The facts file that records what `gh` answers for `numbers`; PR 40 is the
/// merge-after PR outside the batch.
fn record(gh: &Gh, numbers: &[u64]) -> Value {
    let prs: Vec<Value> = numbers
        .iter()
        .map(|n| {
            let v = &gh.prs[n];
            let mut comments = v["comments"].clone();
            for c in comments.as_array_mut().expect("comments") {
                c["url"] = json!("u");
            }
            let mut checks = v["statusCheckRollup"].clone();
            for c in checks.as_array_mut().expect("checks") {
                c["startedAt"] = json!("2026-12-01T00:00:00Z");
                c["completedAt"] = json!("2026-12-01T00:01:00Z");
            }
            let labels = v["labels"].as_array().expect("labels").iter();
            let labels: Vec<Value> = labels.map(|l| l["name"].clone()).collect();
            json!({
                "number": n, "state": fact(v["state"].clone()),
                "head": fact(v["headRefOid"].clone()), "base": fact(v["baseRefName"].clone()),
                "labels": fact(labels), "review_decision": fact(v["reviewDecision"].clone()),
                "comments": fact(comments), "reviews": fact(v["reviews"].clone()),
                "checks": fact(checks),
            })
        })
        .collect();
    let landed = gh.prs[&40]["mergeCommit"]["oid"].clone();
    json!({
        "base_sha": fact(gh.base_sha.clone()),
        "required_checks": fact(REQUIRED.map(str::to_string).to_vec()),
        "landings": [{"number": 40, "state": fact("MERGED"), "merge_commit": fact(landed)}],
        "prs": prs,
    })
}

/// [`fixture`] with its facts file, and every commit in the checkout, whose
/// `origin` is gone.
fn recorded_round() -> (Repos, Gh, PathBuf, PathBuf) {
    let r = repos();
    let (gh, batch) = fixture(&r);
    git(
        &r.checkout,
        &["fetch", "-q", "origin", "main", "one", "two", "gate"],
    );
    let path = r.checkout.with_file_name("facts.json");
    std::fs::write(&path, record(&gh, &[1, 2, 3]).to_string()).expect("write");
    (r, gh, batch, path)
}

/// The same facts give the same members, order, trees and exclusions, with
/// `origin` gone: only the source of the facts differs.
#[test]
fn replay_selects_like_the_live_run() {
    let (r, gh, batch, facts) = recorded_round();
    let live = |json| report(&gh, &args(json), &batch, &r.checkout).expect("runs");
    let (live_text, live_json) = (live(false), live(true));
    git(&r.checkout, &["remote", "remove", "origin"]);
    let before = snapshot(&r.checkout);
    let again = |json| replay_report(&args(json), &batch, &facts, &r.checkout).expect("replays");
    let (text, json) = (again(false), again(true));

    let list = live_text.strip_prefix("mode live\n").expect("marked live");
    assert!(list.contains("\n2 #3 "), "{list}");
    let head = format!("mode replay\nwarning: {}\n", replay::WARNING);
    assert_eq!(text, format!("{head}assumed: 0 fact(s)\n{list}"));

    let mut want: Value = serde_json::from_str(&live_json).expect("JSON");
    assert_eq!(want["repo"], json!("o/r"));
    want.as_object_mut().expect("an object").remove("repo");
    want["mode"] = json!("replay");
    want["replay"] = json!({"warning": replay::WARNING, "assumed_count": 0, "assumed": []});
    assert_eq!(serde_json::from_str::<Value>(&json).expect("JSON"), want);

    assert_eq!((again(false), again(true)), (text, json));
    assert_eq!(snapshot(&r.checkout), before);
}

#[test]
fn replay_counts_and_names_the_assumed_facts() {
    let (r, gh, batch, path) = recorded_round();
    let mut file = record(&gh, &[1, 2, 3]);
    let why = json!("not on\nrecord");
    file["required_checks"] = json!({"value": REQUIRED, "assumed": why});
    file["prs"][1]["labels"] = json!({"value": ["rung:3"], "assumed": why});
    std::fs::write(&path, file.to_string()).expect("write");
    let text = replay_report(&args(false), &batch, &path, &r.checkout).expect("replays");
    let named = "assumed: 2 fact(s)\nrequired_checks: not on record\n#2 labels: not on record\n";
    assert!(text.contains(named), "{text}");
    let json = replay_report(&args(true), &batch, &path, &r.checkout).expect("replays");
    let v: Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(v["replay"]["assumed_count"], json!(2));
    let second = json!({"number": 2, "fact": "labels", "why": "not on record"});
    assert_eq!(v["replay"]["assumed"][1], second);
}

/// The check the build of a batch must call.
#[test]
fn replay_output_is_refused_for_a_build_and_live_is_accepted() {
    let (r, gh, batch, facts) = recorded_round();
    let live = report(&gh, &args(true), &batch, &r.checkout).expect("runs");
    replay::require_live(&live).expect("a live output may be built");
    for json in [false, true] {
        let out = replay_report(&args(json), &batch, &facts, &r.checkout).expect("replays");
        assert!(replay::require_live(&out).is_err(), "{out}");
    }
    let mut unmarked: Value = serde_json::from_str(&live).expect("JSON");
    unmarked.as_object_mut().expect("an object").remove("mode");
    let mut mixed: Value = serde_json::from_str(&live).expect("JSON");
    mixed["replay"] = json!({"assumed_count": 0});
    for bad in [
        String::new(),
        live[..live.len() - 3].to_string(),
        unmarked.to_string(),
        mixed.to_string(),
        report(&gh, &args(false), &batch, &r.checkout).expect("runs"),
    ] {
        assert!(replay::require_live(&bad).is_err(), "{bad}");
    }
}

/// No fetch fills a gap: the checkout lacks the heads, `origin` has them.
#[test]
fn replay_a_missing_commit_is_an_error() {
    let r = repos();
    let (gh, batch) = fixture(&r);
    let path = r.checkout.with_file_name("facts.json");
    std::fs::write(&path, record(&gh, &[1, 2, 3]).to_string()).expect("write");
    let before = snapshot(&r.checkout);
    let err = replay_report(&args(false), &batch, &path, &r.checkout).expect_err("no commit");
    assert!(
        format!("{err:#}").contains("not in this checkout"),
        "{err:#}"
    );
    assert_eq!(snapshot(&r.checkout), before);
    let absent = path.with_file_name("absent.json");
    assert!(replay_report(&args(false), &batch, &absent, &r.checkout).is_err());
}

#[test]
fn replay_refuses_every_malformed_facts_file() {
    let mut landed = good(40, &sha(40));
    landed["state"] = json!("MERGED");
    landed["mergeCommit"] = json!({"oid": sha(41)});
    let gh = Gh::new([good(1, &sha(1)), good(2, &sha(2)), landed]);
    let entries = file(&[entry(1, json!({"merge_after": 40})), entry(2, json!({}))]);
    let entries = input::parse(&entries).expect("valid input");
    let whole = record(&gh, &[1, 2]);
    let parse = |text: &str| replay::parse(text, &entries);
    parse(&whole.to_string()).expect("the whole file parses");

    // (object, key, new value; `None` removes the key)
    let fields = [
        ("", "note", Some(json!(1))),
        ("", "base_sha", None),
        ("", "base_sha", Some(fact("b77a5a681a"))),
        ("", "required_checks", None),
        ("", "required_checks", Some(fact(json!([])))),
        ("", "landings", None),
        ("", "prs", None),
        ("/prs/0", "note", Some(json!(1))),
        ("/prs/0", "number", Some(json!(3))),
        ("/prs/0", "number", Some(json!(2))),
        ("/prs/0", "head", Some(fact(sha(77)))),
        ("/prs/0", "state", Some(fact("DRAFT"))),
        ("/prs/0", "state", Some(fact("MERGED"))),
        ("/prs/0", "merge_commit", Some(fact(sha(41)))),
        ("/prs/0", "labels", None),
        ("/prs/0", "comments", None),
        ("/prs/0", "reviews", None),
        ("/prs/0", "review_decision", None),
        ("/prs/0", "review_decision", Some(fact("MAYBE"))),
        ("/prs/0", "checks", None),
        ("/prs/0/labels", "value", None),
        ("/prs/0/labels", "source", None),
        ("/prs/0/labels", "source", Some(json!(" "))),
        ("/prs/0/labels", "assumed", Some(json!("both"))),
        ("/prs/0/labels", "asumed", Some(json!("a typo"))),
        ("/prs/0/comments/value/0", "authorAssociation", None),
        ("/prs/0/comments/value/0", "note", Some(json!(1))),
        ("/prs/0/checks/value/0", "note", Some(json!(1))),
        ("/prs/0/checks/value/0", "__typename", Some(json!("Other"))),
        ("/prs/0/checks/value/0", "startedAt", Some(json!(""))),
        ("/prs/0/checks/value/0", "conclusion", Some(json!(""))),
        ("/prs/0/checks/value/0", "status", Some(json!("QUEUED"))),
        ("/landings/0", "number", Some(json!(2))),
        ("/landings/0", "state", Some(fact("OPEN"))),
        ("/landings/0", "merge_commit", None),
        ("/landings/0", "merge_commit", Some(fact("abc"))),
    ];
    for (at, key, value) in fields {
        let mut bad = whole.clone();
        let object = bad.pointer_mut(at).and_then(Value::as_object_mut);
        let object = object.expect("an object");
        match value.clone() {
            Some(v) => object.insert(key.to_string(), v),
            None => object.remove(key),
        };
        assert_ne!(bad, whole, "{at} {key}");
        assert!(parse(&bad.to_string()).is_err(), "{at} {key} {value:?}");
    }

    // A PR or a landing too few, and a landing twice.
    let mut fewer = whole.clone();
    fewer["prs"].as_array_mut().expect("prs").pop();
    let mut no_landing = whole.clone();
    no_landing["landings"] = json!([]);
    let mut twice = whole.clone();
    let landing = whole["landings"][0].clone();
    twice["landings"] = json!([landing, landing]);
    for bad in [fewer, no_landing, twice] {
        assert!(parse(&bad.to_string()).is_err(), "{bad}");
    }

    let text = whole.to_string();
    assert!(parse(&text[..text.len() - 1]).is_err());
    let double = text.replacen('{', r#"{"landings": [], "#, 1);
    assert!(parse(&double).is_err(), "a repeated key");
}

#[test]
fn replay_accepts_the_help_example() {
    use clap::CommandFactory as _;
    let cli = crate::cli::Cli::command();
    let verb = cli
        .find_subcommand("pr")
        .and_then(|c| c.find_subcommand("queue-check"))
        .expect("the verb");
    let help = verb.get_long_about().expect("a long help").to_string();
    let from = help.find(r#"{"base_sha""#).expect("the example");
    let to = help.rfind("]}").expect("its end") + 2;
    let one = json!({"number": 101, "head": "1".repeat(40), "merge_after": 100});
    let entries = input::parse(&file(&[one])).expect("valid input");
    let round = replay::parse(&help[from..to], &entries).expect("the example parses");
    let assumed = round.assumed.expect("a replay");
    let names: Vec<&str> = assumed.iter().map(|a| a.fact).collect();
    assert_eq!(
        names,
        ["required_checks", "labels", "review_decision", "base"]
    );
}

/// A word GitHub does not define is an error that names the PR, the field and
/// the accepted words; the selection itself would skip it.
#[test]
fn replay_refuses_an_unknown_word_in_every_closed_field() {
    let mut pr = good(1, &sha(1));
    pr["reviews"] = json!([review("a", "APPROVED", "2026-12-01T00:00:00Z")]);
    let mut landed = good(40, &sha(40));
    landed["state"] = json!("MERGED");
    landed["mergeCommit"] = json!({"oid": sha(41)});
    let gh = Gh::new([pr, landed]);
    let entries = file(&[entry(1, json!({"merge_after": 40}))]);
    let entries = input::parse(&entries).expect("valid input");
    let mut whole = record(&gh, &[1]);
    let status = json!({"__typename": "StatusContext", "context": "scan", "state": "SUCCESS",
                        "startedAt": "2026-12-01T00:00:00Z"});
    let checks = whole["prs"][0]["checks"]["value"].as_array_mut();
    checks.expect("checks").push(status);
    replay::parse(&whole.to_string(), &entries).expect("the whole file parses");

    for (at, word, field, accepted) in [
        ("/prs/0/state/value", "OPENED", "state", "CLOSED"),
        (
            "/prs/0/review_decision/value",
            "CHANGE_REQUESTED",
            "review_decision",
            "CHANGES_REQUESTED",
        ),
        (
            "/prs/0/reviews/value/0/state",
            "CHANGE_REQUESTED",
            "reviews.state",
            "CHANGES_REQUESTED",
        ),
        (
            "/prs/0/reviews/value/0/authorAssociation",
            "ADMIN",
            "reviews.authorAssociation",
            "OWNER",
        ),
        (
            "/prs/0/comments/value/0/authorAssociation",
            "owner",
            "comments.authorAssociation",
            "OWNER",
        ),
        (
            "/prs/0/checks/value/0/status",
            "DONE",
            "checks.status",
            "COMPLETED",
        ),
        (
            "/prs/0/checks/value/0/conclusion",
            "FAILED",
            "checks.conclusion",
            "FAILURE",
        ),
        (
            "/prs/0/checks/value/2/state",
            "FAILED",
            "checks.state",
            "FAILURE",
        ),
        (
            "/prs/0/checks/value/0/__typename",
            "Run",
            "__typename",
            "CheckRun",
        ),
        ("/landings/0/state/value", "LANDED", "state", "MERGED"),
    ] {
        let mut bad = whole.clone();
        *bad.pointer_mut(at).expect("the field") = json!(word);
        let err = replay::parse(&bad.to_string(), &entries).expect_err(at);
        let err = format!("{err:#}");
        let pr = if at.starts_with("/prs") { "#1" } else { "#40" };
        for part in [pr, field, accepted] {
            assert!(err.contains(part), "{at}: `{part}` is not in: {err}");
        }
    }
}

#[test]
fn run_shows_an_admission_on_a_warn() {
    let r = repos();
    let (mut gh, path) = fixture(&r);
    let one = &r.heads[0];
    let warned = gh.prs.get_mut(&1).expect("PR 1");
    warned["comments"] = json!([comment("WARN", one)]);
    let entries = json!([{"number": 1, "head": one, "no_open_high": true},
                         {"number": 3, "head": r.heads[2]}]);
    std::fs::write(&path, json!({"prs": entries}).to_string()).expect("write");
    let text = report(&gh, &args(false), &path, &r.checkout).expect("runs");
    let lines: Vec<&str> = text.lines().filter(|l| l.contains("WARN")).collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(lines[0].starts_with("1 #1 "), "{text}");
    let json = report(&gh, &args(true), &path, &r.checkout).expect("runs");
    let v: Value = serde_json::from_str(&json).expect("JSON");
    assert_eq!(v["members"][0]["on_warn"], json!(true));
    assert_eq!(v["members"][1]["on_warn"], json!(false));
}

/// `--replay` needs `--batch`, and has no repository to read from.
#[test]
fn cli_parses_pr_queue_check_replay() {
    use crate::cli::{Cli, Command, PrCmd};
    use clap::Parser as _;
    let verb = ["trusty-mpm", "pr", "queue-check", "--replay", "f.json"];
    assert!(Cli::try_parse_from(verb).is_err());
    let batch = verb.into_iter().chain(["--batch", "b.json"]);
    let cli = Cli::try_parse_from(batch.clone()).expect("parses");
    let Some(Command::Pr {
        cmd: PrCmd::QueueCheck(args),
    }) = cli.command
    else {
        panic!("expected pr queue-check");
    };
    assert_eq!(args.replay, Some(PathBuf::from("f.json")));
    assert!(Cli::try_parse_from(batch.chain(["--repo", "o/r"])).is_err());
}
