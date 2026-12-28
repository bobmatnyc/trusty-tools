//! `tm pr batch-build <SELECTION>`: the local branch of one merge batch (#14240).
//!
//! Why: a combined branch made by hand can differ from what was selected, and
//! can be built on heads that moved since.
//! What: [`build`] takes the `--json` output of a live selection, compares it
//! with GitHub, repeats the merges in a [`Scratch`] repository and requires the
//! same trees. The checkout gets the objects and, as the very last step, the
//! branch, so every refusal before it leaves nothing to undo. Nothing is pushed
//! and every `gh` call is a read.
//! Test: `build_*` in `tests/build.rs`.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use trusty_mpm::core::attribution::ATTRIBUTION_FOOTER;

use super::super::{EXIT_OK, GhRunner, argv, repo_slug};
use super::input::is_full_sha;
use super::select::{Merged, Repo};
use super::trial::{self, Identity, Scratch};
use super::{WARN_MARK, facts, replay};
use crate::cli::PrBatchBuildArgs;

/// How long the plan may take: it asks the crate selector once per changed path.
const PLAN_LIMIT: Duration = Duration::from_secs(15 * 60);

/// The part of a selection the build reads.
#[derive(Debug, Deserialize)]
struct Selection {
    repo: String,
    base: String,
    base_sha: String,
    members: Vec<Member>,
}

#[derive(Debug, Deserialize)]
struct Member {
    position: usize,
    number: u64,
    head: String,
    tree: String,
    on_warn: bool,
}

/// Run `tm pr batch-build`: create the branch, print it and its checks, exit 0.
///
/// # Errors
///
/// Any refusal or failed call; no branch exists then.
///
/// Test: `build_*`.
pub(crate) fn run<R: GhRunner>(gh: &R, args: &PrBatchBuildArgs) -> anyhow::Result<i32> {
    let checkout = std::env::current_dir().context("cannot read the current directory")?;
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    print!("{}", build(gh, &args.selection, &checkout, &today)?);
    Ok(EXIT_OK)
}

/// Build `rollup/<date>` in `checkout` from the selection in `file`.
///
/// Test: `build_makes_one_commit_per_member_with_the_selected_trees`.
pub(super) fn build<R: GhRunner>(
    gh: &R,
    file: &Path,
    checkout: &Path,
    date: &str,
) -> anyhow::Result<String> {
    let text = std::fs::read_to_string(file)
        .with_context(|| format!("cannot read the selection {}", file.display()))?;
    replay::require_live(&text)?;
    let chosen = parse(&text).with_context(|| format!("selection {}", file.display()))?;
    let branch = format!("rollup/{date}");
    let name = format!("refs/heads/{branch}");
    ensure!(
        !trial::branch_exists(checkout, &name)?,
        "the branch {branch} exists; it is not changed"
    );
    let who = Identity::of(checkout)?;
    require_unmoved(gh, &chosen)?;

    let heads: Vec<&str> = chosen.members.iter().map(|m| m.head.as_str()).collect();
    let scratch = Scratch::open(checkout, &chosen.base_sha, &heads)?;
    let mut merged = chosen.base_sha.clone();
    let mut tip = chosen.base_sha.clone();
    let mut out = String::new();
    for m in &chosen.members {
        let n = m.number;
        let (commit, tree) = match scratch.trial(&merged, &m.head)? {
            Merged::Clean { commit, tree } => (commit, tree),
            Merged::Conflict(paths) => bail!("PR #{n} conflicts in {}", paths.join(", ")),
        };
        ensure!(
            tree == m.tree,
            "PR #{n} gives the tree {tree}, and the selection says {}",
            m.tree
        );
        // The merge commit only carries the ancestry the next merge needs. The
        // branch gets one plain commit per PR, so no message of a member, and no
        // closing keyword in one, comes along.
        merged = commit;
        tip = scratch.commit(&tree, &tip, &message(m), &who)?;
        let mark = if m.on_warn { WARN_MARK } else { "" };
        let (at, head) = (m.position, &m.head);
        out += &format!("{at} #{n} {head} commit {tip} tree {tree}{mark}\n");
    }
    let checks = plan(&scratch, &chosen.base_sha, &tip)?;
    scratch.export(checkout, &tip)?;
    scratch.close()?;
    trial::create_branch(checkout, &name, &tip)?;
    let head = format!("branch {branch} {tip}\n");
    let base = format!("base {} {}\n", chosen.base, chosen.base_sha);
    Ok(head + &base + &out + &checks)
}

/// Parse the selection, refusing one that names no complete batch.
fn parse(text: &str) -> anyhow::Result<Selection> {
    let s: Selection = serde_json::from_str(text)?;
    ensure!(!s.members.is_empty(), "it selects no PR");
    ensure!(is_full_sha(&s.base_sha), "`base_sha` is not a full sha");
    for (i, m) in s.members.iter().enumerate() {
        ensure!(
            m.position == i + 1,
            "PR #{} is not at its position {}",
            m.number,
            m.position
        );
        ensure!(
            is_full_sha(&m.head) && is_full_sha(&m.tree),
            "PR #{} has no full `head` and `tree`",
            m.number
        );
    }
    Ok(s)
}

/// Compare the selection with GitHub as it is now: the repository of this
/// checkout, the tip of the base, and each PR's state, base and head.
///
/// Test: `build_refuses_what_moved_and_names_it`.
fn require_unmoved<R: GhRunner>(gh: &R, chosen: &Selection) -> anyhow::Result<()> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Live {
        number: u64,
        state: String,
        head_ref_oid: String,
        base_ref_name: String,
    }
    let slug = repo_slug(gh, None)?;
    ensure!(
        slug.eq_ignore_ascii_case(&chosen.repo),
        "the selection is for {}, and this checkout is {slug}",
        chosen.repo
    );
    let base = facts::base_tip(gh, &slug, &chosen.base)?;
    ensure!(
        base == chosen.base_sha,
        "the base `{}` moved from {} to {base}; select again",
        chosen.base,
        chosen.base_sha
    );
    for m in &chosen.members {
        let n = m.number;
        let num = n.to_string();
        let fields = "number,state,headRefOid,baseRefName";
        let a = argv(&["pr", "view", &num, "--repo", &slug, "--json", fields]);
        let live: Live = serde_json::from_str(&gh.run(&a)?.stdout_ok(&a)?)
            .with_context(|| format!("cannot read PR #{n}"))?;
        ensure!(live.number == n, "asked for PR #{n}, got #{}", live.number);
        ensure!(live.state == "OPEN", "PR #{n} is {}", live.state);
        ensure!(
            live.base_ref_name == chosen.base,
            "PR #{n} targets `{}`, not `{}`",
            live.base_ref_name,
            chosen.base
        );
        ensure!(
            live.head_ref_oid == m.head,
            "the head of PR #{n} moved from {} to {}; select again",
            m.head,
            live.head_ref_oid
        );
    }
    Ok(())
}

/// The commit message of one member. It holds no text from GitHub, so a title
/// or body cannot bring a closing keyword.
fn message(m: &Member) -> String {
    let n = m.number;
    format!(
        "PR #{n} in a merge batch\n\nHead {}\n\nRefs #{n}\n\n{ATTRIBUTION_FOOTER}\n",
        m.head
    )
}

/// The checks `test_gate.py plan` names for `base..head`, as it prints them.
///
/// What: the plan runs in a checkout of `head`, with that commit's own script:
/// the script refuses a tree whose selector differs from its own. It runs no
/// check.
///
/// # Errors
///
/// Any exit but 0, which includes an unclassified path (exit 5), and a plan
/// that is for other commits or holds no check.
///
/// Test: `build_stops_at_an_unclassified_path`, `build_refuses_an_unusable_plan`,
/// `build_refuses_a_batch_without_a_plan_script`.
pub(super) fn plan(scratch: &Scratch, base: &str, head: &str) -> anyhow::Result<String> {
    let tree = scratch.check_out(head)?;
    let script = tree.join("scripts/test_gate.py");
    ensure!(
        script.is_file(),
        "the batch has no scripts/test_gate.py to plan its checks"
    );
    let file = tree.with_file_name("plan.json");
    let mut cmd = Command::new("python3");
    cmd.arg(&script)
        .args(["plan", "--tier", "combined", "--base", base, "--head", head])
        .arg("--repo")
        .arg(&tree)
        .arg("--out")
        .arg(&file)
        .current_dir(&tree)
        .stdin(Stdio::null());
    trusty_common::git::remove_redirects(&mut cmd);
    let (code, printed, failure) = trial::run_within(cmd, "test_gate.py plan", PLAN_LIMIT)?;
    ensure!(code == Some(0), "{failure}\n{}", printed.trim_end());
    let text = std::fs::read_to_string(&file).context("the plan wrote no file")?;
    let made: Value = serde_json::from_str(&text).context("cannot parse the plan")?;
    let checks = made.get("checks").and_then(Value::as_array);
    ensure!(
        made["base"] == base && made["head"] == head && checks.is_some_and(|c| !c.is_empty()),
        "the plan is for other commits or names no check"
    );
    Ok(printed)
}
