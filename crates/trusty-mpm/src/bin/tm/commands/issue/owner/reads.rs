//! Every read behind `tm issue owner`, as one all-or-nothing step (#8250).
//!
//! Why: a read that failed, was cut off or could not be parsed must not look
//! like "nothing found". [`gather`] therefore returns every fact or a reason.
//! What: `gh` and `git` run through the [`CommandRunner`] in [`Ctx`]; worktree
//! markers are read through [`Ctx::maker`]. Nothing here writes.
//! Test: `owner_every_failed_read_is_unclear_8250`,
//! `owner_every_unparsable_read_is_unclear_8250`,
//! `owner_every_cut_off_read_is_unclear_8250`.

use std::path::Path;

use serde::Deserialize;

use super::work;
use super::{Ctx, clean};

/// Most open PRs one listing may return; a full page may be cut off.
pub(super) const OPEN_PR_LIMIT: usize = 1000;
/// Most merged PRs read for one branch.
pub(super) const MERGED_PR_LIMIT: usize = 100;
/// Most unpushed commits read.
pub(super) const COMMIT_LIMIT: usize = 200;

/// One issue comment.
#[derive(Debug, Clone)]
pub(super) struct Comment {
    /// Author, `None` when GitHub names none.
    pub(super) login: Option<String>,
    /// Raw text.
    pub(super) body: String,
    /// Web address, when GitHub gives one.
    pub(super) url: Option<String>,
}

/// Who made a piece of work, as far as it can be proven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Maker {
    /// A worktree marker names the calling session.
    Me,
    /// It is the checkout the command runs in, and no marker contradicts it.
    Checkout,
    /// A PR author with another login.
    Login(String),
    /// Not provable.
    Unknown,
}

/// A PR, branch, worktree or commit that exists for the issue.
#[derive(Debug, Clone)]
pub(super) struct Work {
    /// What it is, already [`clean`]ed.
    pub(super) what: String,
    /// Who made it.
    pub(super) by: Maker,
}

/// Everything the verdict needs.
#[derive(Debug, Default)]
pub(super) struct Facts {
    /// The number is a pull request.
    pub(super) pull_request: bool,
    /// The issue is closed.
    pub(super) closed: bool,
    /// Current assignees.
    pub(super) assignees: Vec<String>,
    /// The in-progress label, when the issue carries one.
    pub(super) in_progress: Option<String>,
    /// All comments, in list order.
    pub(super) comments: Vec<Comment>,
    /// The login `gh` acts as.
    pub(super) login: String,
    /// Work that exists for the issue.
    pub(super) work: Vec<Work>,
    /// PRs and commits that only mention the issue.
    pub(super) mentions: Vec<String>,
}

#[derive(Deserialize)]
struct User {
    login: String,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

#[derive(Deserialize)]
struct RawIssue {
    number: u64,
    state: String,
    assignees: Vec<User>,
    labels: Vec<Label>,
    comments: usize,
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawComment {
    user: Option<User>,
    body: String,
    #[serde(default)]
    html_url: Option<String>,
}

/// Run one command, or say which read failed.
pub(super) fn read(ctx: &Ctx, program: &str, args: &[&str], what: &str) -> Result<String, String> {
    match ctx.runner.run(program, args) {
        Ok(out) if out.success => Ok(out.stdout),
        // git's own text may repeat a remote URL, so only gh's is quoted.
        Ok(out) if program == "gh" => Err(format!(
            "reading {what} failed: {}",
            clean(out.stderr.lines().next().unwrap_or("no message"))
        )),
        Ok(_) => Err(format!("reading {what} failed")),
        Err(_) => Err(format!("reading {what} failed: `{program}` could not run")),
    }
}

/// Read every fact about `issue`, in `repo` or in the checkout's repository.
pub(super) fn gather(ctx: &Ctx, issue: u64, repo: Option<&str>) -> Result<Facts, String> {
    if let Some(repo) = repo {
        valid_slug(repo)?;
    }
    let at = format!("repos/{}/issues/{issue}", repo.unwrap_or("{owner}/{repo}"));
    let text = read(ctx, "gh", &["api", &at], "the issue")?;
    let raw: RawIssue =
        serde_json::from_str(&text).map_err(|_| "the issue could not be parsed".to_string())?;
    if raw.number != issue {
        return Err(format!("GitHub answered with issue {}", raw.number));
    }
    if raw.pull_request.is_some() {
        return Ok(Facts {
            pull_request: true,
            ..Facts::default()
        });
    }
    let closed = match raw.state.as_str() {
        "open" => false,
        "closed" => true,
        _ => return Err("the issue state could not be parsed".to_string()),
    };
    let comments = comments(ctx, &at, raw.comments)?;
    let login = read(ctx, "gh", &["api", "user", "--jq", ".login"], "your login")?;
    let login = login.trim().to_string();
    let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '[' | ']');
    if login.is_empty() || !login.chars().all(valid) {
        return Err("your login could not be parsed".to_string());
    }
    let mut facts = Facts {
        pull_request: false,
        closed,
        assignees: raw.assignees.into_iter().map(|u| u.login).collect(),
        in_progress: raw
            .labels
            .into_iter()
            .map(|l| l.name)
            .find(|l| super::is_in_progress(l)),
        comments,
        login,
        work: Vec::new(),
        mentions: Vec::new(),
    };
    work::gather(ctx, issue, repo, &mut facts)?;
    Ok(facts)
}

/// All comments of the issue, checked against the count the issue reports.
fn comments(ctx: &Ctx, at: &str, expected: usize) -> Result<Vec<Comment>, String> {
    let path = format!("{at}/comments?per_page=100");
    let text = read(ctx, "gh", &["api", "--paginate", &path], "the comments")?;
    // Depending on its version, gh prints one array or one array per page.
    let pages = serde_json::Deserializer::from_str(&text)
        .into_iter::<Vec<RawComment>>()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "the comments could not be parsed".to_string())?;
    if pages.is_empty() {
        return Err("the comments could not be parsed".to_string());
    }
    let comments: Vec<Comment> = pages
        .into_iter()
        .flatten()
        .map(|c| Comment {
            login: c.user.map(|u| u.login),
            body: c.body,
            url: c.html_url,
        })
        .collect();
    // More than expected is a comment posted between the two reads.
    if comments.len() < expected {
        return Err(format!(
            "the comments were cut off: {} of {expected} read",
            comments.len()
        ));
    }
    Ok(comments)
}

/// Whether `line` is a comment of its own on the issue, read from GitHub.
///
/// Why: a post that reports an error may still have arrived (#8250 B3).
/// Test: `claim_that_arrived_despite_an_error_goes_on_8250`.
pub(super) fn has_comment(ctx: &Ctx, issue: u64, line: &str) -> Result<bool, String> {
    let at = format!("repos/{{owner}}/{{repo}}/issues/{issue}");
    Ok(comments(ctx, &at, 0)?.iter().any(|c| c.body.trim() == line))
}

/// Accept only a plain `owner/repo`.
fn valid_slug(repo: &str) -> Result<(), String> {
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with(['-', '.'])
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match repo.split_once('/') {
        Some((owner, name)) if part(owner) && part(name) => Ok(()),
        _ => Err(format!("`{}` is not an owner/repo name", clean(repo))),
    }
}

/// Whether `text` holds `issue` as a whole number, not inside a longer one.
///
/// Test: `owner_a_longer_number_is_not_the_issue_8250`.
pub(super) fn names_number(text: &str, issue: u64) -> bool {
    let number = issue.to_string();
    text.split(|c: char| !c.is_ascii_digit())
        .any(|run| run == number)
}

/// Whether `text` holds `#<issue>`.
pub(super) fn names_hash(text: &str, issue: u64) -> bool {
    let number = issue.to_string();
    text.split('#').skip(1).any(|rest| {
        rest.strip_prefix(&number)
            .is_some_and(|after| !after.starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// The last component of `path`, where a worktree carries its issue number.
pub(super) fn dir_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
}
