//! `tm pr batch-build` (#14240), over throwaway local repositories. The plan
//! script is a stand-in committed to them; no test needs a network.

use super::super::{rollup, trial};
use super::*;

const DATE: &str = "2026-12-26";
const BRANCH: &str = "refs/heads/rollup/2026-12-26";

/// A stand-in for `scripts/test_gate.py`: it wants a clean checkout at `head`,
/// holds on `unknown.xyz`, plans nothing when `no-checks.txt` is there, and names
/// another base when `other-commits.txt` is.
const PLAN: &str = r#"
import json, os, subprocess, sys
args = dict(zip(sys.argv[2::2], sys.argv[3::2]))
repo = args["--repo"]
git = lambda *a: subprocess.run(["git", "-C", repo, *a], check=True, capture_output=True, text=True).stdout.strip()
if sys.argv[1] != "plan" or git("rev-parse", "HEAD") != args["--head"] or git("status", "--porcelain"):
    sys.exit(2)
has = lambda name: os.path.exists(os.path.join(repo, name))
if has("unknown.xyz"):
    print("  unclassified: unknown.xyz")
    sys.exit(5)
checks = [] if has("no-checks.txt") else [{"id": "test:a"}]
base = args["--head"] if has("other-commits.txt") else args["--base"]
json.dump({"base": base, "head": args["--head"], "checks": checks}, open(args["--out"], "w"))
print("  required  test:a  [stable]  cargo test -p a")
"#;

/// A live selection of PRs 1 to 3 and the checkout it is built in.
struct Batch {
    _dir: tempfile::TempDir,
    origin: PathBuf,
    checkout: PathBuf,
    selection: PathBuf,
    main: String,
    gh: Gh,
}

/// PR `n` adds the file `paths[n - 1]`; the checkout has a staged edit, an
/// unstaged edit and a stash of its own.
fn batch(paths: [&str; 3]) -> Batch {
    let dir = tempfile::tempdir().expect("tempdir");
    let origin = dir.path().join("origin");
    let checkout = dir.path().join("checkout");
    std::fs::create_dir(&origin).expect("mkdir");
    git(&origin, &["init", "-q", "-b", "main"]);
    commit(&origin, "f.txt", "base\n");
    commit(&origin, "g.txt", "base\n");
    let main = commit(&origin, "scripts/test_gate.py", PLAN);
    let names = [origin.display().to_string(), checkout.display().to_string()];
    git(dir.path(), &["clone", "-q", &names[0], &names[1]]);
    let prs: Vec<Value> = (1u64..)
        .zip(paths)
        .map(|(n, path)| {
            git(&origin, &["checkout", "-q", "-B", &format!("pr{n}"), &main]);
            commit(&origin, path, &format!("PR {n}\n"));
            git(&origin, &["commit", "-q", "--amend", "-m", "Fixes #7"]);
            let mut pr = good(n, &git(&origin, &["rev-parse", "HEAD"]));
            pr["title"] = json!("Closes #7");
            pr["body"] = json!("Resolves #7");
            pr
        })
        .collect();
    git(&origin, &["checkout", "-q", "main"]);

    for (key, value) in [
        ("user.name", "tester"),
        ("user.email", "tester@users.noreply.github.com"),
    ] {
        git(&checkout, &["config", key, value]);
    }
    std::fs::write(checkout.join("f.txt"), "stashed\n").expect("write");
    git(&checkout, &["stash", "-q"]);
    std::fs::write(checkout.join("f.txt"), "staged\n").expect("write");
    git(&checkout, &["add", "f.txt"]);
    std::fs::write(checkout.join("g.txt"), "unstaged\n").expect("write");

    let entries: Vec<Value> = prs
        .iter()
        .map(|p| json!({"number": p["number"], "head": p["headRefOid"]}))
        .collect();
    let mut gh = Gh::new(prs);
    gh.base_sha = main.clone();
    let list = dir.path().join("batch.json");
    std::fs::write(&list, file(&entries)).expect("write");
    let selected = report(&gh, &args(true), &list, &checkout).expect("selects");
    let selection = dir.path().join("selection.json");
    std::fs::write(&selection, selected).expect("write");
    gh.seen.borrow_mut().clear();
    trial::STARTED.take();
    Batch {
        _dir: dir,
        origin,
        checkout,
        selection,
        main,
        gh,
    }
}

const CLEAN: [&str; 3] = ["a.txt", "b.txt", "c.txt"];

impl Batch {
    fn build(&self) -> anyhow::Result<String> {
        rollup::build(&self.gh, &self.selection, &self.checkout, DATE)
    }

    /// Change the saved selection.
    fn edit(&self, change: impl FnOnce(&mut Value)) {
        let mut v = self.selected();
        change(&mut v);
        std::fs::write(&self.selection, v.to_string()).expect("write");
    }

    fn selected(&self) -> Value {
        let text = std::fs::read_to_string(&self.selection).expect("read");
        serde_json::from_str(&text).expect("JSON")
    }

    /// The build is refused with a message that holds `part`, and leaves no
    /// branch, ref, worktree or scratch directory behind.
    fn refused(&self, part: &str) {
        let before = (snapshot(&self.checkout), snapshot(&self.origin));
        let err = self.build().expect_err(part);
        let err = format!("{err:#}");
        assert!(err.contains(part), "`{part}` is not in: {err}");
        let after = (snapshot(&self.checkout), snapshot(&self.origin));
        assert!(after == before, "{part}: something was left behind");
        self.no_scratch_left();
    }

    /// The commands run since the last look, each with the directory of its
    /// `-C` and its words from the subcommand on.
    fn started(&self) -> Vec<(PathBuf, Vec<String>)> {
        let all = trial::STARTED.take().into_iter();
        all.filter(|words| words[0] == "git")
            .map(|words| {
                let (mut dir, mut at) = (PathBuf::new(), 1);
                while words[at].starts_with('-') {
                    if words[at] == "-C" {
                        dir = PathBuf::from(&words[at + 1]);
                    }
                    let takes_value = words[at] == "-C" || words[at] == "-c";
                    at += if takes_value { 2 } else { 1 };
                }
                (dir, words[at..].to_vec())
            })
            .collect()
    }

    fn no_scratch_left(&self) {
        for (dir, words) in self.started() {
            assert!(dir == self.checkout || !dir.exists(), "{dir:?} {words:?}");
        }
    }
}

#[test]
fn build_makes_one_commit_per_member_with_the_selected_trees() {
    let b = batch(CLEAN);
    b.edit(|v| v["members"][1]["on_warn"] = json!(true));
    let before = snapshot(&b.checkout);
    let out = b.build().expect("builds");
    b.no_scratch_left();

    let log = |format: &str| {
        let range = format!("{}..{BRANCH}", b.main);
        let format = format!("--format={format}");
        git(&b.checkout, &["log", "--reverse", &format, &range])
    };
    let selected = b.selected();
    let members = selected["members"].as_array().expect("members");
    let trees: Vec<&str> = members.iter().filter_map(|m| m["tree"].as_str()).collect();
    assert_eq!(log("%T").lines().collect::<Vec<_>>(), trees);
    assert_eq!(trees.len(), 3);
    // One line of single-parent commits, from the named base on.
    let commits = log("%H");
    let mut parents = vec![b.main.as_str()];
    parents.extend(commits.lines());
    let tip = parents.pop().expect("a tip");
    assert_eq!(log("%P").lines().collect::<Vec<_>>(), parents);

    let who = "tester <tester@users.noreply.github.com>";
    for line in log("%an <%ae>%n%cn <%ce>").lines() {
        assert_eq!(line, who);
    }
    for (commit, m) in commits.lines().zip(members) {
        let text = git(&b.checkout, &["log", "-1", "--format=%B", commit]);
        assert!(text.contains(&format!("\nRefs #{}\n", m["number"])));
        assert!(text.contains(m["head"].as_str().expect("a head")));
        let last = text.lines().last().expect("a last line");
        assert_eq!(last, trusty_mpm::core::attribution::ATTRIBUTION_FOOTER);
        // The title, body and commits of every PR carry one.
        let text = text.to_lowercase();
        let mut words = text.split(|c: char| !c.is_alphabetic());
        let closing = crate::commands::pr::body::CLOSING_KEYWORDS;
        assert!(!words.any(|w| closing.contains(&w)), "{text}");
    }

    let head = format!("branch rollup/{DATE} {tip}\nbase main {}\n1 #1 ", b.main);
    assert!(out.starts_with(&head), "{out}");
    assert!(
        out.ends_with("  required  test:a  [stable]  cargo test -p a\n"),
        "{out}"
    );

    let lines: Vec<&str> = out.lines().skip(2).collect();
    for (line, m) in lines.iter().zip(members) {
        let head = m["head"].as_str().expect("a head");
        assert!(line.contains(&format!(" {head} commit ")), "{line}");
        assert_eq!(line.contains("WARN"), m["number"] == json!(2), "{line}");
    }

    // Only objects and the branch with its log are new.
    let mut after = snapshot(&b.checkout);
    let git_dir = b.checkout.join(".git");
    let is_new = |p: &Path| {
        p.starts_with(git_dir.join("objects"))
            || p.starts_with(git_dir.join("refs/heads/rollup"))
            || p.starts_with(git_dir.join("logs/refs/heads/rollup"))
    };
    after.retain(|p, _| !is_new(p));
    let mut before = before;
    before.retain(|p, _| !is_new(p));
    assert!(after == before, "the checkout changed");
    assert_eq!(
        git(
            &b.checkout,
            &["fsck", "--connectivity-only", "--no-dangling"]
        ),
        ""
    );
}

/// Every `git` and `gh` command of a whole build, one by one.
#[test]
fn build_pushes_nothing_and_only_reads_github() {
    let b = batch(CLEAN);
    let origin = snapshot(&b.origin);
    b.build().expect("builds");
    let started = b.started();
    let count = |verb: &str| started.iter().filter(|(_, w)| w[0] == verb).count();
    assert_eq!((count("merge-tree"), count("commit-tree")), (3, 6));
    let mut writes = Vec::new();
    for (dir, words) in &started {
        let known = [
            "rev-parse",
            "remote",
            "init",
            "fetch",
            "cat-file",
            "merge-tree",
            "commit-tree",
            "config",
            "for-each-ref",
            "update-ref",
            "checkout",
        ];
        assert!(known.contains(&words[0].as_str()), "{words:?}");
        if words[0] == "remote" {
            assert_eq!(words[1..], ["get-url", "origin"]);
        }
        let reads = ["rev-parse", "remote", "config", "for-each-ref"];
        if *dir == b.checkout && !reads.contains(&words[0].as_str()) {
            writes.push(words);
        }
    }
    // In the checkout: a fetch from the scratch directory, then the branch.
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert_eq!(writes[0][0], "fetch");
    let url = b.origin.display().to_string();
    assert!(!writes[0].contains(&url), "{writes:?}");
    assert_eq!(writes[1][..3], ["update-ref", "--no-deref", BRANCH]);

    let seen = b.gh.seen.borrow();
    assert_eq!(seen.len(), 5, "{seen:?}");
    for call in seen.iter() {
        let read = match call[0].as_str() {
            "repo" | "pr" => call[1] == "view",
            _ => call[0] == "api" && call[2] == "--jq" && call.len() == 4,
        };
        assert!(read, "{call:?}");
    }
    assert!(snapshot(&b.origin) == origin, "origin changed");
}

#[test]
fn build_refuses_a_replay_and_every_malformed_selection() {
    let b = batch(CLEAN);
    let whole = b.selected();
    b.edit(|v| v["mode"] = json!("replay"));
    b.refused("replay");
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 6] = [
        ("selects no PR", |v| v["members"] = json!([])),
        ("missing field `repo`", |v| {
            v.as_object_mut().expect("an object").remove("repo");
        }),
        ("not at its position", |v| {
            v["members"].as_array_mut().expect("members").swap(0, 1);
        }),
        ("no full `head` and `tree`", |v| {
            v["members"][1]["head"] = json!("abc");
        }),
        ("no full `head` and `tree`", |v| {
            v["members"][1]["tree"] = json!("");
        }),
        ("`base_sha` is not a full sha", |v| {
            v["base_sha"] = json!("HEAD");
        }),
    ];
    for (part, change) in edits {
        std::fs::write(&b.selection, whole.to_string()).expect("write");
        b.edit(change);
        b.refused(part);
    }
    std::fs::write(&b.selection, "mode live\n").expect("write");
    b.refused("not a whole");
    std::fs::remove_file(&b.selection).expect("remove");
    b.refused("cannot read the selection");
}

#[test]
fn build_refuses_what_moved_and_names_it() {
    let mut b = batch(CLEAN);
    b.edit(|v| v["repo"] = json!("o/other"));
    b.refused("the selection is for o/other");
    b.edit(|v| v["repo"] = json!("o/r"));

    b.gh.base_sha = sha(9);
    b.refused("the base `main` moved");
    b.gh.base_sha = b.main.clone();

    for (key, value, part) in [
        ("headRefOid", json!(sha(9)), "the head of PR #2 moved"),
        ("state", json!("CLOSED"), "PR #2 is CLOSED"),
        ("baseRefName", json!("next"), "PR #2 targets `next`"),
    ] {
        let pr = b.gh.prs.get_mut(&2).expect("PR 2");
        let was = std::mem::replace(&mut pr[key], value);
        b.refused(part);
        b.gh.prs.get_mut(&2).expect("PR 2")[key] = was;
    }
    b.build().expect("builds once nothing moved");
}

#[test]
fn build_never_moves_an_existing_branch() {
    let b = batch(CLEAN);
    git(
        &b.checkout,
        &["branch", &format!("rollup/{DATE}"), "HEAD~1"],
    );
    b.refused("exists");
    // One made while the batch was built: git itself refuses.
    let was = git(&b.checkout, &["rev-parse", BRANCH]);
    assert!(trial::create_branch(&b.checkout, BRANCH, &b.main).is_err());
    assert_eq!(git(&b.checkout, &["rev-parse", BRANCH]), was);
}

#[test]
fn build_refuses_another_tree_and_a_conflict() {
    let b = batch(CLEAN);
    let whole = b.selected();
    b.edit(|v| v["members"][2]["tree"] = json!(sha(5)));
    b.refused("PR #3 gives the tree");
    std::fs::write(&b.selection, whole.to_string()).expect("write");

    // PR 2 writes the same path as PR 1, so the selection left it out.
    let b = batch(["a.txt", "a.txt", "c.txt"]);
    let head = b.gh.prs[&2]["headRefOid"].clone();
    b.edit(|v| {
        assert_eq!(v["excluded"][0]["reason"], json!("text conflict"));
        v["members"][1]["number"] = json!(2);
        v["members"][1]["head"] = head;
    });
    b.refused("PR #2 conflicts in a.txt");
}

#[test]
fn build_stops_at_an_unclassified_path() {
    batch(["a.txt", "unknown.xyz", "c.txt"]).refused("unclassified: unknown.xyz");
}

#[test]
fn build_refuses_an_unusable_plan() {
    for path in ["no-checks.txt", "other-commits.txt"] {
        batch(["a.txt", path, "c.txt"]).refused("for other commits or names no check");
    }
}

#[test]
fn build_refuses_a_batch_without_a_plan_script() {
    let r = repos();
    let s = Scratch::open(&r.checkout, &r.main, &[]).expect("opens");
    let err = rollup::plan(&s, &r.main, &r.main).expect_err("no script");
    assert!(err.to_string().contains("no scripts/test_gate.py"), "{err}");
}

#[test]
fn build_refuses_an_address_that_is_not_noreply() {
    let b = batch(CLEAN);
    let set = |email: &str| git(&b.checkout, &["config", "user.email", email]);
    set("tester@example.com");
    b.refused("noreply");
}

#[test]
fn build_each_failed_call_is_an_error() {
    let mut b = batch(CLEAN);
    for call in ["repo view", "git/ref/heads", "pr view 3"] {
        b.gh.fail = Some(call);
        b.refused("HTTP 502");
    }
    b.gh.fail = None;
    git(&b.checkout, &["remote", "remove", "origin"]);
    b.refused("git remote get-url origin");
}

#[test]
fn cli_parses_pr_batch_build() {
    use crate::cli::{Cli, Command, PrCmd};
    use clap::Parser as _;
    let verb = ["trusty-mpm", "pr", "batch-build"];
    assert!(Cli::try_parse_from(verb).is_err());
    let cli = Cli::try_parse_from(verb.into_iter().chain(["s.json"])).expect("parses");
    let Some(Command::Pr {
        cmd: PrCmd::BatchBuild(args),
    }) = cli.command
    else {
        panic!("expected pr batch-build");
    };
    assert_eq!(args.selection, PathBuf::from("s.json"));
}
