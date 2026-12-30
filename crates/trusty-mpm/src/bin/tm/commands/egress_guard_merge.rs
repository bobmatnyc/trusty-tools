//! The merge rule of `tm hook --egress-guard` (#14782).
//!
//! Why: owner ruling 2026-12-30 — open PRs reach `main` in tested batches,
//! and the refusal must cover the direct `gh pr merge` path as well as the
//! PM's own `tm pr merge`. `tm pr merge` owns the batch rules (they need
//! GitHub reads a hook cannot make in its 10 s); this rule closes every other
//! way to merge or to arm a merge. It lives in the egress guard because that
//! hook is written into every tm session and `[pm_guard] enabled = false`
//! does not remove it (`egress_guard.rs`, `core/config.rs` `PmGuardConfig`).
//! What: [`check`] judges a call every earlier rule allowed, for every caller.
//! A Bash command is read through `plain_reading` and `shell_segments_map`
//! (segments, `bash -c` and `eval` strings, substitutions), each segment's
//! program by `resolve_program_word` past leading shell keywords and `(`
//! (`do`, `then`, `{`, `!`; critic C2). It denies `gh pr merge` unless its
//! one flag is `--disable-auto` (the hold, which stays open), a `gh api` call
//! that is not a GET to `repos/<o>/<r>/pulls/<n>/merge`, a GraphQL
//! `mergePullRequest` or `enablePullRequestAutoMerge`, a `curl` or `wget` URL
//! to that endpoint, and an MCP tool named `merge_pull_request` or
//! `enable_pull_request_auto_merge`. A segment that will not lex is scanned
//! as raw words. It reads no network. `tm pr merge` runs `gh` as its own
//! child, which no hook sees.
//! Ruling 8 (Architect 14:26Z): the rule binds only the repositories in
//! `batch_gate::GATED_REPOS` (trusty-tools). The repositories are every one the
//! call names: `-R`/`--repo` in each spelling at any position, `GH_REPO=`, a PR
//! URL, an endpoint's `repos/<o>/<r>`, an MCP tool's `owner`/`repo`. With none
//! named, the `origin` of the payload's `cwd` (a local `git config` read)
//! decides, unless the command changes directory. A name that is not a literal
//! `owner/repo` (`{owner}`, `$OWNER`), a GraphQL mutation, and a command that
//! changes directory are gated (fail closed, critic C4).
//! Residuals, each on purpose: a script run by path (its body is not read),
//! aliases, functions and `gh alias`, `gh` extensions, an endpoint built from
//! variables, a GraphQL query read from a file. Branch protection still
//! requires a PR for `main`, so a direct push stays refused by GitHub.
//! Test: `egress_guard_merge_tests.rs`; end to end in
//! `tests/tm_hook_merge_outside_tm_14782.rs`.

use serde_json::Value;

use crate::commands::egress_guard::{BASH_TOOL, Verdict};
use crate::commands::hook_stdin::HookStdinError;
use crate::commands::pm_guard_bash::{
    UnplaceableWrite, keyword_words, plain_reading, shell_segments_map, split_heredoc_bodies,
    tokenize,
};
use crate::commands::pm_guard_work_budget as work_budget;
use crate::commands::pr::batch_gate::{is_gated, literal_repo};
use crate::commands::program_word::{Unresolved, resolve_program_word};

/// The audit slug of this rule; GP-058 in the guard policy table.
pub(crate) const MERGE_RULE: &str = "merge-outside-tm";

/// The GraphQL mutations that merge a PR or arm its merge.
const MERGE_MUTATIONS: [&str; 2] = ["mergePullRequest", "enablePullRequestAutoMerge"];

/// The MCP tool names that merge a PR or arm its merge.
const MERGE_TOOLS: [&str; 2] = ["merge_pull_request", "enable_pull_request_auto_merge"];

/// The `gh api` flags that add a field, which makes the default method POST.
const FIELD_FLAGS: [&str; 5] = ["-f", "-F", "--field", "--raw-field", "--input"];

/// A merge found in a call, and every repository it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// What merges, as the deny text names it.
    pub(crate) what: String,
    /// Each repository the call names: `Some(owner/repo)` for a literal name,
    /// `None` for one this rule cannot read, which is gated.
    pub(crate) repos: Vec<Option<String>>,
}

impl Found {
    fn new(what: String, repos: Vec<Option<String>>) -> Self {
        Self { what, repos }
    }
}

/// `first`, or this rule's deny for a call `first` allows.
///
/// Test: `merge_outside_tm_binds_trusty_tools_only_14782`, `merge_outside_tm_denies_each_shape_14782`,
/// `merge_outside_tm_allows_reads_and_holds_14782`,
/// `merge_outside_tm_denies_an_mcp_merge_tool_14782`,
/// `merge_outside_tm_reads_every_repo_spelling_14782`.
pub(crate) fn check(first: Verdict, read: &Result<Value, HookStdinError>) -> Verdict {
    let (Verdict::Allow, Ok(payload)) = (&first, read) else {
        return first;
    };
    let Some(tool) = payload.get("tool_name").and_then(Value::as_str) else {
        return first;
    };
    let command = payload
        .pointer("/tool_input/command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let found = if let Some(name) = MERGE_TOOLS
        .iter()
        .find(|t| tool.rsplit("__").next() == Some(**t))
    {
        let field = |k: &str| payload.pointer(&format!("/tool_input/{k}"))?.as_str();
        let repo = field("owner")
            .zip(field("repo"))
            .and_then(|(o, r)| literal_repo(&format!("{o}/{r}")));
        Some(Found::new(format!("the MCP tool `{name}`"), vec![repo]))
    } else if tool == BASH_TOOL {
        // Its own budget: what the rules before it spent must not refuse a call here.
        work_budget::open(work_budget::CALL_LIMIT);
        plain_reading::judge_payload(payload, |payload| {
            merge_in(payload.pointer("/tool_input/command")?.as_str()?)
        })
    } else {
        None
    };
    let Some(mut found) = found else {
        return first;
    };
    // #14782 critic C4: `GH_REPO=` anywhere in the command names a repository too.
    found.repos.extend(gh_repo_names(command));
    let gated = if found.repos.is_empty() {
        // #14782 critic C4: after a `cd` the `cwd` origin is not the repository.
        moves_cwd(command) || cwd_repo(payload).as_deref().is_none_or(is_gated)
    } else {
        found
            .repos
            .iter()
            .any(|r| r.as_deref().is_none_or(is_gated))
    };
    if gated { deny(&found.what) } else { first }
}

/// The `owner/repo` of the payload `cwd`'s `origin`, or `None`.
///
/// What: a bounded local `git config` read (`derive_github_path`); no network.
fn cwd_repo(payload: &Value) -> Option<String> {
    let cwd = payload.get("cwd")?.as_str()?;
    let path = trusty_common::github_path::derive_github_path(std::path::Path::new(cwd))?;
    literal_repo(&format!("{}/{}", path.owner, path.repo))
}

/// Each `GH_REPO=<value>` in `command`, read as [`literal_repo`] reads it.
fn gh_repo_names(command: &str) -> Vec<Option<String>> {
    command
        .match_indices("GH_REPO")
        .map(|(at, _)| {
            let value = command[at + "GH_REPO".len()..].strip_prefix('=');
            let value = value.map(|v| {
                let end = v.find(|c: char| c.is_whitespace() || c == ';' || c == '&' || c == '|');
                v[..end.unwrap_or(v.len())].trim_matches(['\'', '"'])
            });
            value.and_then(literal_repo)
        })
        .collect()
}

/// Whether `command` changes directory (`cd`, `pushd`) before it can merge.
fn moves_cwd(command: &str) -> bool {
    command
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '{' | '}'))
        .any(|w| w == "cd" || w == "pushd")
}

/// The deny for a merge found as `what`.
fn deny(what: &str) -> Verdict {
    Verdict::Deny {
        check: MERGE_RULE,
        reason: format!(
            "tm hook --egress-guard denies this merge ({what}): a PR merges only through \
             `tm pr merge <n>`, which checks the compatible peers, the batch record and the \
             staleness of the evidence (#14782). Auto-merge is not armed by any path; \
             `gh pr merge <n> --disable-auto` (a hold) is allowed. `[pm_guard] enabled = \
             false` does not turn this rule off."
        ),
    }
}

/// What in `command` merges a PR, or `None`.
///
/// Test: `merge_outside_tm_denies_each_shape_14782`.
pub(crate) fn merge_in(command: &str) -> Option<Found> {
    let walked = shell_segments_map(
        command,
        &|segment: &str| -> Result<Vec<Found>, UnplaceableWrite> {
            Ok(segment_merge(segment).into_iter().collect())
        },
    );
    match walked {
        Ok(found) => found.into_iter().next(),
        Err(_) => raw_merge(command),
    }
}

/// The merge one segment runs, read by its program word.
fn segment_merge(segment: &str) -> Option<Found> {
    let (text, bodies) = split_heredoc_bodies(segment);
    let Ok(argv) = tokenize(&text) else {
        return raw_merge(segment);
    };
    // #14782 critic C2: `do gh pr merge`, `then …`, `{ …; }`, `! …`, `( … )`.
    let mut skip = 0;
    loop {
        let mut next = skip + keyword_words(&argv, skip).0;
        while argv.get(next).is_some_and(|w| w == "(") {
            next += 1;
        }
        if next == skip {
            break;
        }
        skip = next;
    }
    let argv = argv.get(skip..).unwrap_or_default();
    let at = match resolve_program_word(argv) {
        Ok(word) if word.lookup => return None,
        Ok(word) => word.index,
        Err(Unresolved) => return raw_merge(&argv.join(" ")),
    };
    let rest = argv.get(at + 1..).unwrap_or_default();
    match basename(argv.get(at)?) {
        "gh" => gh_merge(rest, &bodies),
        "curl" | "wget" => rest
            .iter()
            .find(|w| w.contains("api.github.com/") && is_merge_endpoint(w))
            .map(|w| Found::new(format!("a request to `{w}`"), vec![endpoint_repo(w)])),
        _ => None,
    }
}

/// `gh` words split into the repositories `-R`/`--repo` name (each spelling,
/// any position), the positional words and the other flags.
fn gh_words(words: &[String]) -> (Vec<Option<String>>, Vec<&str>, Vec<&str>) {
    let (mut repos, mut pos, mut flags) = (Vec::new(), Vec::new(), Vec::new());
    let mut i = 0;
    while let Some(w) = words.get(i).map(String::as_str) {
        i += 1;
        if w == "-R" || w == "--repo" {
            repos.push(words.get(i).and_then(|v| literal_repo(v)));
            i += 1;
        } else if let Some(v) = w.strip_prefix("--repo=") {
            repos.push(literal_repo(v));
        } else if let Some(v) = w.strip_prefix("-R").filter(|v| !v.is_empty()) {
            // `-Rowner/repo` and `-R=owner/repo` (critic C4).
            repos.push(literal_repo(v.strip_prefix('=').unwrap_or(v)));
        } else if w.len() > 1 && w.starts_with('-') {
            flags.push(w);
        } else {
            pos.push(w);
        }
    }
    (repos, pos, flags)
}

/// The merge `gh <rest>` runs, or `None`.
fn gh_merge(rest: &[String], bodies: &[String]) -> Option<Found> {
    // #14782 critic C1: `gh pr -R o/r merge 1` puts the flag between the words.
    let (mut repos, pos, flags) = gh_words(rest);
    match (pos.first().copied(), pos.get(1).copied()) {
        (Some("pr"), Some("merge")) => {
            // #14782 critic M2: the hold is `--disable-auto` alone, beside `-R`.
            if flags == ["--disable-auto"] && pos.len() <= 3 {
                return None;
            }
            for p in pos.iter().skip(2) {
                if p.contains("://") || p.contains("/pull/") {
                    repos.push(literal_repo(p));
                }
            }
            Some(Found::new("`gh pr merge`".to_string(), repos))
        }
        (Some("api"), _) => {
            let at = rest.iter().position(|w| w == "api")?;
            api_merge(rest.get(at + 1..).unwrap_or_default(), bodies, repos)
        }
        _ => None,
    }
}

/// The merge `gh api <args>` runs, or `None`.
fn api_merge(args: &[String], bodies: &[String], repos: Vec<Option<String>>) -> Option<Found> {
    let texts = args.iter().chain(bodies);
    if let Some(m) = texts
        .flat_map(|t| MERGE_MUTATIONS.iter().filter(move |m| t.contains(**m)))
        .next()
    {
        // A mutation names a PR by node id, so its repository is unknown: gated.
        return Some(Found::new(
            format!("the GraphQL mutation `{m}`"),
            vec![None],
        ));
    }
    let endpoint = args
        .iter()
        .find(|w| !w.starts_with('-') && is_merge_endpoint(w))?;
    let method = method_of(args);
    let has_field = args.iter().any(|w| {
        FIELD_FLAGS
            .iter()
            .any(|f| w == f || (w.starts_with(f) && w.len() > f.len()))
    });
    let mut repos = repos;
    repos.push(endpoint_repo(endpoint));
    match method.as_deref() {
        Some(m) if m.eq_ignore_ascii_case("GET") => None,
        None if !has_field => None,
        _ => Some(Found::new(format!("`gh api` to `{endpoint}`"), repos)),
    }
}

/// The `-X` / `--method` value of a `gh api` argv, in any spelling, a short
/// cluster behind `-i` included (`-iX PUT`, critic M2).
fn method_of(args: &[String]) -> Option<String> {
    for (i, w) in args.iter().enumerate() {
        if w == "--method" {
            return args.get(i + 1).cloned();
        }
        if let Some(v) = w.strip_prefix("--method=") {
            return Some(v.to_string());
        }
        if w.starts_with("--") {
            continue;
        }
        if let Some(cluster) = w.strip_prefix('-')
            && let Some(v) = cluster.trim_start_matches('i').strip_prefix('X')
        {
            let v = v.strip_prefix('=').unwrap_or(v);
            return if v.is_empty() {
                args.get(i + 1).cloned()
            } else {
                Some(v.to_string())
            };
        }
    }
    None
}

/// Whether `word` names `repos/<o>/<r>/pulls/<n>/merge`, with or without a host.
fn is_merge_endpoint(word: &str) -> bool {
    let path = word.split(['?', '#']).next().unwrap_or_default();
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    matches!(
        parts.as_slice(),
        [.., "pulls", n, "merge"] if !n.is_empty()
    )
}

/// The literal `owner/repo` of a `.../repos/<o>/<r>/pulls/<n>/merge` word;
/// `None` for a placeholder or variable (`{owner}`, `$REPO`; critic C4).
fn endpoint_repo(word: &str) -> Option<String> {
    let path = word.split(['?', '#']).next().unwrap_or_default();
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    match parts.as_slice() {
        [.., "repos", o, r, "pulls", _, "merge"] => literal_repo(&format!("{o}/{r}")),
        _ => None,
    }
}

/// The program name of `word`: its basename, past a leading `\`.
fn basename(word: &str) -> &str {
    let word = word.trim_start_matches('\\');
    word.rsplit('/').next().unwrap_or(word)
}

/// The fail-closed scan of a text the parsers cannot read: raw words with
/// their quotes removed. Its repository is unknown, so it is gated.
fn raw_merge(text: &str) -> Option<Found> {
    if let Some(m) = MERGE_MUTATIONS.iter().find(|m| text.contains(**m)) {
        return Some(Found::new(
            format!("the GraphQL mutation `{m}`"),
            vec![None],
        ));
    }
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| w.replace(['\'', '"', '\\'], ""))
        .collect();
    if let Some(at) = words.iter().position(|w| basename(w) == "gh")
        && let Some(found) = gh_merge(&words[at + 1..], &[])
    {
        return Some(Found::new(found.what, vec![None]));
    }
    words
        .iter()
        .find(|w| w.contains("pulls/") && is_merge_endpoint(w))
        .map(|w| Found::new(format!("a request to `{w}`"), vec![None]))
}

#[cfg(test)]
#[path = "egress_guard_merge_tests.rs"]
mod tests;
