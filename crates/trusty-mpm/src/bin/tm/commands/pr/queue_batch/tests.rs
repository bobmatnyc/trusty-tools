//! `tm pr queue-check --batch` (#14240). The selection tests use recorded
//! facts; the `git_*` and `run_*` tests use throwaway local repositories. No
//! test needs a network.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::super::{GhRun, GhRunner};
use super::select::{CAP, GATE_SCRIPTS, Merged, Reason, Repo, Selection, select};
use super::{facts, input, report, trial::Scratch};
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
        Ok(Merged::Clean(format!("{onto}+{head}")))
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
    let Merged::Clean(tip) = s.trial(&r.main, one).expect("merges") else {
        panic!("`one` is text-clean on main");
    };
    let clash = s.trial(&tip, two).expect("answers");
    assert_eq!(clash, Merged::Conflict(vec!["f.txt".to_string()]));
    // `two` alone is clean: only the merged tip conflicts with it.
    assert!(matches!(
        s.trial(&r.main, two).expect("merges"),
        Merged::Clean(_)
    ));
    assert!(matches!(
        s.trial(&tip, gate).expect("merges"),
        Merged::Clean(_)
    ));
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

#[test]
fn run_prints_the_same_bytes_and_changes_nothing() {
    let r = repos();
    let (gh, path) = fixture(&r);
    let before = snapshot(&r.checkout);
    let text = report(&gh, &args(false), &path, &r.checkout).expect("runs");
    let [one, two, gate] = &r.heads;
    assert_eq!(
        text,
        format!(
            "base main {}\nbatch: 2 PR(s)\n1 #1 {one}\n2 #3 {gate}\nexcluded: 1 PR(s)\n\
             #2 {two} text conflict: conflicts in f.txt\n",
            r.main
        )
    );
    let json = report(&gh, &args(true), &path, &r.checkout).expect("runs");
    let v: Value = serde_json::from_str(&json).expect("one JSON object");
    assert_eq!(v["base_sha"], json!(r.main));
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
