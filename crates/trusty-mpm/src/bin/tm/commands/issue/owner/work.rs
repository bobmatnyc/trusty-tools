//! The PRs, branches, worktrees and unpushed commits of one issue (#8250).
//!
//! Why: line 3 of the rule, and its exception to line 1, ask whether such work
//! exists and who made it.
//! What: [`gather`] lists the work and proves a maker only from a worktree
//! marker, the checkout the command runs in, or a PR author's login. A branch
//! whose PR is merged is skipped unless it has commits the merged head lacks.
//! Test: `owner_*work*`, `owner_*branch*` and `owner_*worktree*` in `tests.rs`.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::Deserialize;
use trusty_mpm::session_manager::worktree_maker::WorktreeMaker;

use super::ledger::same;
use super::reads::{
    COMMIT_LIMIT, Facts, MERGED_PR_LIMIT, Maker, OPEN_PR_LIMIT, Work, dir_name, names_hash,
    names_number, read,
};
use super::{Ctx, clean};
use crate::commands::pr::metadata::implemented_issues;

/// Most branches holding one commit that are looked up on GitHub.
const BRANCHES_PER_COMMIT: usize = 20;

#[derive(Deserialize)]
struct Author {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenPr {
    number: u64,
    title: String,
    head_ref_name: String,
    author: Author,
    body: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergedPr {
    head_ref_oid: String,
}

/// One worktree of this clone.
struct Tree {
    path: String,
    head: String,
    branch: Option<String>,
    by: Maker,
}

/// The reads of one run that later steps share.
struct Scan<'a> {
    ctx: &'a Ctx<'a>,
    repo: Option<&'a str>,
    trees: Vec<Tree>,
    /// Path of the worktree the command runs in.
    here: String,
    /// Heads of the merged PRs of each branch looked up so far.
    merged: HashMap<String, Vec<String>>,
}

/// Add the issue's work to `facts`.
pub(super) fn gather(
    ctx: &Ctx,
    issue: u64,
    repo: Option<&str>,
    facts: &mut Facts,
) -> Result<(), String> {
    let prs = open_prs(ctx, repo)?;
    let remote = remote_branches(ctx, issue, repo)?;
    let local = local_branches(ctx)?;
    let here = read(
        ctx,
        "git",
        &["rev-parse", "--show-toplevel"],
        "the checkout",
    )?;
    let here = here.trim_end_matches('\n').to_string();
    let trees = worktrees(ctx, &here)?;
    let mut scan = Scan {
        ctx,
        repo,
        trees,
        here,
        merged: HashMap::new(),
    };

    let mut authors: HashMap<&str, &str> = HashMap::new();
    for pr in &prs {
        if !same(&pr.author.login, &facts.login) {
            authors.insert(&pr.head_ref_name, &pr.author.login);
        }
        let head = names_number(&pr.head_ref_name, issue);
        if head || is_its_work(&pr.title, &pr.body, issue) {
            let by = if same(&pr.author.login, &facts.login) {
                scan.branch_maker(&pr.head_ref_name, None)
            } else {
                Maker::Login(pr.author.login.clone())
            };
            let what = format!(
                "open PR {} by {} from branch {}",
                pr.number,
                clean(&pr.author.login),
                clean(&pr.head_ref_name)
            );
            facts.work.push(Work { what, by });
        } else if names_hash(&pr.title, issue) || names_hash(&pr.body, issue) {
            facts.mentions.push(format!("open PR {}", pr.number));
        }
    }

    let named = local.iter().filter(|(name, _)| names_number(name, issue));
    let branches = remote
        .iter()
        .map(|b| ("remote", b))
        .chain(named.map(|b| ("local", b)));
    for (kind, (name, tip)) in branches {
        if scan.is_merged(name, tip)? {
            continue;
        }
        let by = match authors.get(name.as_str()) {
            Some(login) => Maker::Login((*login).to_string()),
            None => scan.branch_maker(name, Some(tip)),
        };
        let what = format!("{kind} branch {}", clean(name));
        facts.work.push(Work { what, by });
    }

    for at in 0..scan.trees.len() {
        let tree = &scan.trees[at];
        let branch = tree.branch.clone();
        let named = names_number(dir_name(&tree.path), issue)
            || branch.as_deref().is_some_and(|b| names_number(b, issue));
        if !named {
            continue;
        }
        let what = format!("worktree {}", clean(&tree.path));
        let (head, by) = (tree.head.clone(), tree.by.clone());
        if let Some(branch) = branch
            && scan.is_merged(&branch, &head)?
        {
            continue;
        }
        facts.work.push(Work { what, by });
    }
    commits(&mut scan, issue, facts)
}

/// Whether a PR or commit with this title and body is work for the issue, and
/// not only a mention: the rule covers the issues the work implements.
///
/// Test: `owner_a_mention_is_reported_and_is_not_work_8250`.
fn is_its_work(title: &str, body: &str, issue: u64) -> bool {
    names_hash(title, issue) || implemented_issues(body).iter().any(|l| l.number == issue)
}

/// Every open PR of the repository.
///
/// The whole list, not a search: a search can miss a PR that was just opened.
fn open_prs(ctx: &Ctx, repo: Option<&str>) -> Result<Vec<OpenPr>, String> {
    let limit = OPEN_PR_LIMIT.to_string();
    let mut args = vec!["pr", "list", "--state", "open", "--limit", limit.as_str()];
    args.extend(["--json", "number,title,headRefName,author,body"]);
    args.extend(repo.iter().flat_map(|r| ["--repo", *r]));
    let text = read(ctx, "gh", &args, "the open PRs")?;
    let prs: Vec<OpenPr> =
        serde_json::from_str(&text).map_err(|_| "the open PRs could not be parsed".to_string())?;
    if prs.len() >= OPEN_PR_LIMIT {
        return Err(format!("the open PRs were cut off at {OPEN_PR_LIMIT}"));
    }
    Ok(prs)
}

/// Remote branches whose name holds the issue number, with their tips.
fn remote_branches(
    ctx: &Ctx,
    issue: u64,
    repo: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    let remote = match repo {
        None => "origin".to_string(),
        Some(repo) => remote_of(ctx, repo)?,
    };
    let pattern = format!("*{issue}*");
    let args = ["ls-remote", "--heads", remote.as_str(), pattern.as_str()];
    let mut found = refs(&read(ctx, "git", &args, "the remote branches")?)?;
    found.retain(|(name, _)| names_number(name, issue));
    Ok(found)
}

/// `origin` when it is `repo`, else the same URL with `repo` in its place.
fn remote_of(ctx: &Ctx, repo: &str) -> Result<String, String> {
    let url = read(ctx, "git", &["remote", "get-url", "origin"], "the remote")?;
    let url = url.trim();
    let origin = trusty_common::github_path::parse_remote_url(url)
        .map_err(|_| "the origin URL could not be parsed".to_string())?
        .owner_repo();
    Ok(if same(&origin, repo) {
        "origin".to_string()
    } else {
        url.replacen(&origin, repo, 1)
    })
}

/// Every local branch, with its tip.
fn local_branches(ctx: &Ctx) -> Result<Vec<(String, String)>, String> {
    let args = [
        "for-each-ref",
        "--format=%(objectname)%09%(refname)",
        "refs/heads",
    ];
    refs(&read(ctx, "git", &args, "the local branches")?)
}

/// Parse `<object>\t<refs/heads/name>` lines into (name, object).
fn refs(text: &str) -> Result<Vec<(String, String)>, String> {
    text.lines()
        .map(|line| {
            let (object, name) = line.split_once('\t')?;
            let name = name.strip_prefix("refs/heads/")?;
            (is_object(object) && !name.is_empty()).then(|| (name.to_string(), object.to_string()))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| "a branch list could not be parsed".to_string())
}

/// Whether `text` is a full git object id.
fn is_object(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Every worktree of the clone, with its maker.
fn worktrees(ctx: &Ctx, here: &str) -> Result<Vec<Tree>, String> {
    let text = read(
        ctx,
        "git",
        &["worktree", "list", "--porcelain"],
        "the worktrees",
    )?;
    let unparsed = || "the worktree list could not be parsed".to_string();
    let mut trees = Vec::new();
    for block in text.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let mut lines = block.lines();
        let path = lines.next().and_then(|l| l.strip_prefix("worktree "));
        let path = path.ok_or_else(unparsed)?;
        let rest: Vec<&str> = lines.collect();
        if rest.contains(&"bare") {
            continue;
        }
        let field = |key: &str| rest.iter().find_map(|l| l.strip_prefix(key));
        let head = field("HEAD ")
            .filter(|h| is_object(h))
            .ok_or_else(unparsed)?;
        let branch = field("branch refs/heads/").map(str::to_string);
        if branch.is_none() && !rest.contains(&"detached") {
            return Err(unparsed());
        }
        trees.push(Tree {
            path: path.to_string(),
            head: head.to_string(),
            branch,
            by: tree_maker(ctx, path, here),
        });
    }
    if trees.is_empty() {
        return Err(unparsed());
    }
    Ok(trees)
}

/// Who made the worktree at `path`.
fn tree_maker(ctx: &Ctx, path: &str, here: &str) -> Maker {
    let maker = (ctx.maker)(Path::new(path));
    let named = match &maker {
        Some(WorktreeMaker::Session(id) | WorktreeMaker::AgentOf(id)) => Some(id),
        None => None,
    };
    if named.is_some_and(|id| ctx.me.sessions.iter().any(|s| s == id)) {
        return Maker::Me;
    }
    // A dispatched agent's marker names a Claude session id, which changes when
    // that session restarts, so only a managed session's id contradicts.
    if path == here && !matches!(maker, Some(WorktreeMaker::Session(_))) {
        return Maker::Checkout;
    }
    Maker::Unknown
}

impl Scan<'_> {
    /// Who made branch `name`, from the worktrees that hold it.
    fn branch_maker(&self, name: &str, tip: Option<&str>) -> Maker {
        let holds = |t: &&Tree| t.branch.as_deref() == Some(name) && t.by != Maker::Unknown;
        if let Some(tree) = self.trees.iter().find(holds) {
            return tree.by.clone();
        }
        // A branch pushed under another name than the local one.
        self.trees
            .iter()
            .find(|t| t.path == self.here && Some(t.head.as_str()) == tip)
            .map_or(Maker::Unknown, |t| t.by.clone())
    }

    /// Whether a merged PR already holds everything on branch `name`.
    ///
    /// A branch with commits its merged PR lacks is live work again.
    /// Test: `owner_a_merged_branch_with_newer_commits_counts_8250`.
    fn is_merged(&mut self, name: &str, tip: &str) -> Result<bool, String> {
        let heads = match self.merged.get(name) {
            Some(heads) => heads.clone(),
            None => {
                let heads = merged_heads(self.ctx, self.repo, name)?;
                self.merged.insert(name.to_string(), heads.clone());
                heads
            }
        };
        if heads.iter().any(|h| h == tip) {
            return Ok(true);
        }
        // A merged head this clone lacks fails the test and counts as work.
        Ok(heads.iter().any(|head| {
            let args = ["merge-base", "--is-ancestor", tip, head.as_str()];
            read(self.ctx, "git", &args, "a merged head").is_ok()
        }))
    }
}

/// Heads of the merged PRs opened from branch `name`.
fn merged_heads(ctx: &Ctx, repo: Option<&str>, name: &str) -> Result<Vec<String>, String> {
    let limit = MERGED_PR_LIMIT.to_string();
    let head = format!("--head={name}");
    let mut args = vec!["pr", "list", "--state", "merged", head.as_str()];
    args.extend(["--limit", limit.as_str(), "--json", "headRefOid"]);
    args.extend(repo.iter().flat_map(|r| ["--repo", *r]));
    let text = read(ctx, "gh", &args, "the merged PRs")?;
    let prs: Vec<MergedPr> = serde_json::from_str(&text)
        .map_err(|_| "the merged PRs could not be parsed".to_string())?;
    if prs.len() >= MERGED_PR_LIMIT {
        return Err(format!("the merged PRs were cut off at {MERGED_PR_LIMIT}"));
    }
    let heads: Vec<String> = prs.into_iter().map(|p| p.head_ref_oid).collect();
    if !heads.iter().all(|h| is_object(h)) {
        return Err("the merged PRs could not be parsed".to_string());
    }
    Ok(heads)
}

/// Add the unpushed commits that name the issue, one entry per branch.
///
/// `--all` includes detached worktree heads, which `--branches` misses.
/// Test: `owner_an_unpushed_commit_on_a_detached_worktree_counts_8250`.
fn commits(scan: &mut Scan, issue: u64, facts: &mut Facts) -> Result<(), String> {
    let grep = format!("--grep=#{issue}");
    let count = format!("--max-count={}", COMMIT_LIMIT + 1);
    let mut args = vec!["log", "--all", "--not", "--remotes", "--fixed-strings"];
    args.extend(["--no-show-signature", grep.as_str(), count.as_str()]);
    args.push("--format=%H%x1f%B%x1e");
    let text = read(scan.ctx, "git", &args, "the unpushed commits")?;
    let unparsed = || "the unpushed commits could not be parsed".to_string();
    // Every record ends with the separator, so a cut-off last one is visible.
    let mut records: Vec<&str> = text.split('\x1e').collect();
    if records.pop().is_some_and(|tail| !tail.trim().is_empty()) {
        return Err(unparsed());
    }
    if records.len() > COMMIT_LIMIT {
        return Err(format!(
            "the unpushed commits were cut off at {COMMIT_LIMIT}"
        ));
    }
    let mut found: BTreeMap<String, Maker> = BTreeMap::new();
    for record in records {
        let (sha, message) = record
            .trim_start()
            .split_once('\x1f')
            .ok_or_else(unparsed)?;
        if !is_object(sha) {
            return Err(unparsed());
        }
        if !names_hash(message, issue) {
            continue;
        }
        let short = &sha[..10];
        let subject = message.lines().next().unwrap_or_default();
        if !is_its_work(subject, message, issue) {
            facts.mentions.push(format!("unpushed commit {short}"));
            continue;
        }
        if let Some((what, by)) = commit_place(scan, sha)? {
            found.insert(what, by);
        }
    }
    facts
        .work
        .extend(found.into_iter().map(|(what, by)| Work { what, by }));
    Ok(())
}

/// Where an unpushed commit lives and who made that place; `None` when a
/// merged PR already holds it.
fn commit_place(scan: &mut Scan, sha: &str) -> Result<Option<(String, Maker)>, String> {
    let contains = format!("--contains={sha}");
    let format = "--format=%(objectname)%09%(refname)";
    let args = ["for-each-ref", contains.as_str(), format, "refs/heads"];
    let holding = refs(&read(scan.ctx, "git", &args, "the branches of a commit")?)?;
    let on = |name: &str| format!("unpushed commits on branch {}", clean(name));
    for (name, tip) in &holding {
        let by = scan.branch_maker(name, Some(tip));
        if by != Maker::Unknown {
            return Ok(Some((on(name), by)));
        }
    }
    for (name, tip) in holding.iter().take(BRANCHES_PER_COMMIT) {
        if scan.is_merged(name, tip)? {
            return Ok(None);
        }
    }
    if let Some((name, _)) = holding.first() {
        return Ok(Some((on(name), Maker::Unknown)));
    }
    // On no branch: a detached worktree, a stash or a tag.
    let ctx = scan.ctx;
    let held = |head: &str| {
        let args = ["merge-base", "--is-ancestor", sha, head];
        read(ctx, "git", &args, "a worktree head").is_ok()
    };
    let mut detached = scan.trees.iter().filter(|t| t.branch.is_none());
    let tree = detached.find(|t| held(&t.head));
    Ok(Some(match tree {
        Some(t) => (
            format!("unpushed commits in worktree {}", clean(&t.path)),
            t.by.clone(),
        ),
        None => ("unpushed commits on no branch".to_string(), Maker::Unknown),
    }))
}
