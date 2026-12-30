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
//! program by `resolve_program_word`. It denies `gh pr merge` unless it
//! carries `--disable-auto` (the hold, which stays open), a `gh api` call
//! that is not a GET to `repos/<o>/<r>/pulls/<n>/merge`, a GraphQL
//! `mergePullRequest` or `enablePullRequestAutoMerge`, a `curl` or `wget` URL
//! to that endpoint, and an MCP tool named `merge_pull_request` or
//! `enable_pull_request_auto_merge`. A segment that will not lex is scanned
//! as raw words. It reads no network. `tm pr merge` runs `gh` as its own
//! child, which no hook sees.
//! Ruling 8 (Architect 14:26Z): the rule binds only the repositories in
//! `batch_gate::GATED_REPOS` (trusty-tools). The repository is the one the call
//! names (`-R`/`--repo`, an endpoint's `repos/<o>/<r>`, an MCP tool's
//! `owner`/`repo`), else the `origin` of the payload's `cwd` (a local `git
//! config` read). A repository it cannot name is gated (fail closed).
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
    UnplaceableWrite, plain_reading, shell_segments_map, split_heredoc_bodies, tokenize,
};
use crate::commands::pm_guard_work_budget as work_budget;
use crate::commands::pr::batch_gate::is_gated;
use crate::commands::program_word::{Unresolved, resolve_program_word};

/// The audit slug of this rule; GP-058 in the guard policy table.
pub(crate) const MERGE_RULE: &str = "merge-outside-tm";

/// The GraphQL mutations that merge a PR or arm its merge.
const MERGE_MUTATIONS: [&str; 2] = ["mergePullRequest", "enablePullRequestAutoMerge"];

/// The MCP tool names that merge a PR or arm its merge.
const MERGE_TOOLS: [&str; 2] = ["merge_pull_request", "enable_pull_request_auto_merge"];

/// The `gh api` flags that add a field, which makes the default method POST.
const FIELD_FLAGS: [&str; 5] = ["-f", "-F", "--field", "--raw-field", "--input"];

/// A merge found in a call, and the repository it names when it names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// What merges, as the deny text names it.
    pub(crate) what: String,
    /// The `owner/repo` the call itself names.
    pub(crate) repo: Option<String>,
}

impl Found {
    fn new(what: String, repo: Option<String>) -> Self {
        Self { what, repo }
    }
}

/// `first`, or this rule's deny for a call `first` allows.
///
/// Test: `merge_outside_tm_binds_trusty_tools_only_14782`, `merge_outside_tm_denies_each_shape_14782`,
/// `merge_outside_tm_allows_reads_and_holds_14782`,
/// `merge_outside_tm_denies_an_mcp_merge_tool_14782`.
pub(crate) fn check(first: Verdict, read: &Result<Value, HookStdinError>) -> Verdict {
    let (Verdict::Allow, Ok(payload)) = (&first, read) else {
        return first;
    };
    let Some(tool) = payload.get("tool_name").and_then(Value::as_str) else {
        return first;
    };
    let found = if let Some(name) = MERGE_TOOLS
        .iter()
        .find(|t| tool.rsplit("__").next() == Some(**t))
    {
        let field = |k: &str| payload.pointer(&format!("/tool_input/{k}"))?.as_str();
        let repo = field("owner")
            .zip(field("repo"))
            .map(|(o, r)| format!("{o}/{r}"));
        Some(Found::new(format!("the MCP tool `{name}`"), repo))
    } else if tool == BASH_TOOL {
        // Its own budget: what the rules before it spent must not refuse a call here.
        work_budget::open(work_budget::CALL_LIMIT);
        plain_reading::judge_payload(payload, |payload| {
            merge_in(payload.pointer("/tool_input/command")?.as_str()?)
        })
    } else {
        None
    };
    let Some(found) = found else {
        return first;
    };
    let repo = found.repo.clone().or_else(|| cwd_repo(payload));
    // #14782 ruling 8: a repository it cannot name is gated (fail closed).
    if repo.as_deref().is_none_or(is_gated) {
        deny(&found.what)
    } else {
        first
    }
}

/// The `owner/repo` of the payload `cwd`'s `origin`, or `None`.
///
/// What: a bounded local `git config` read (`derive_github_path`); no network.
fn cwd_repo(payload: &Value) -> Option<String> {
    let cwd = payload.get("cwd")?.as_str()?;
    let path = trusty_common::github_path::derive_github_path(std::path::Path::new(cwd))?;
    Some(format!("{}/{}", path.owner, path.repo))
}

/// The `owner/repo` of a `-R` value (`[HOST/]OWNER/REPO`).
fn flag_repo(value: &str) -> Option<String> {
    let parts: Vec<&str> = value.trim_end_matches('/').split('/').collect();
    match parts.as_slice() {
        [.., o, r] if !o.is_empty() && !r.is_empty() => Some(format!("{o}/{r}")),
        _ => None,
    }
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
    let at = match resolve_program_word(&argv) {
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
            .map(|w| Found::new(format!("a request to `{w}`"), endpoint_repo(w))),
        _ => None,
    }
}

/// The merge `gh <rest>` runs, or `None`.
fn gh_merge(rest: &[String], bodies: &[String]) -> Option<Found> {
    let mut i = 0;
    let mut repo = None;
    while let Some(w) = rest.get(i) {
        match w.as_str() {
            "-R" | "--repo" => {
                repo = rest.get(i + 1).and_then(|v| flag_repo(v));
                i += 2;
            }
            _ if w.starts_with("--repo=") || (w.starts_with("-R") && w.len() > 2) => {
                repo = flag_repo(w.trim_start_matches("--repo=").trim_start_matches("-R"));
                i += 1;
            }
            _ => break,
        }
    }
    let words = rest.get(i..).unwrap_or_default();
    match (
        words.first().map(String::as_str),
        words.get(1).map(String::as_str),
    ) {
        (Some("pr"), Some("merge")) if !words.iter().any(|w| w == "--disable-auto") => {
            // `gh pr merge 5 -R o/r`: the flag may follow the verb.
            let after = words.iter().position(|w| w == "-R" || w == "--repo");
            let after = after
                .and_then(|at| words.get(at + 1))
                .and_then(|v| flag_repo(v));
            let joined = words
                .iter()
                .find_map(|w| w.strip_prefix("--repo="))
                .and_then(flag_repo);
            Some(Found::new(
                "`gh pr merge`".to_string(),
                after.or(joined).or(repo),
            ))
        }
        (Some("api"), _) => api_merge(&words[1..], bodies, repo),
        _ => None,
    }
}

/// The merge `gh api <args>` runs, or `None`.
fn api_merge(args: &[String], bodies: &[String], repo: Option<String>) -> Option<Found> {
    let texts = args.iter().chain(bodies);
    if let Some(m) = texts
        .flat_map(|t| MERGE_MUTATIONS.iter().filter(move |m| t.contains(**m)))
        .next()
    {
        return Some(Found::new(format!("the GraphQL mutation `{m}`"), repo));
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
    match method.as_deref() {
        Some(m) if m.eq_ignore_ascii_case("GET") => None,
        None if !has_field => None,
        _ => Some(Found::new(
            format!("`gh api` to `{endpoint}`"),
            endpoint_repo(endpoint),
        )),
    }
}

/// The `-X` / `--method` value of a `gh api` argv, in any spelling.
fn method_of(args: &[String]) -> Option<String> {
    for (i, w) in args.iter().enumerate() {
        if w == "-X" || w == "--method" {
            return args.get(i + 1).cloned();
        }
        if let Some(v) = w.strip_prefix("--method=") {
            return Some(v.to_string());
        }
        if let Some(v) = w.strip_prefix("-X") {
            return Some(v.trim_start_matches('=').to_string());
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

/// The `owner/repo` of a `.../repos/<o>/<r>/pulls/<n>/merge` word.
fn endpoint_repo(word: &str) -> Option<String> {
    let path = word.split(['?', '#']).next().unwrap_or_default();
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    match parts.as_slice() {
        [.., "repos", o, r, "pulls", _, "merge"] => Some(format!("{o}/{r}")),
        _ => None,
    }
}

/// The program name of `word`: its basename, past a leading `\`.
fn basename(word: &str) -> &str {
    let word = word.trim_start_matches('\\');
    word.rsplit('/').next().unwrap_or(word)
}

/// The fail-closed scan of a text the parsers cannot read: raw words with
/// their quotes removed.
fn raw_merge(text: &str) -> Option<Found> {
    if let Some(m) = MERGE_MUTATIONS.iter().find(|m| text.contains(**m)) {
        return Some(Found::new(format!("the GraphQL mutation `{m}`"), None));
    }
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| w.replace(['\'', '"', '\\'], ""))
        .collect();
    let gh_pr_merge = words
        .windows(3)
        .any(|w| basename(&w[0]) == "gh" && w[1] == "pr" && w[2] == "merge")
        && !words.iter().any(|w| w == "--disable-auto");
    if gh_pr_merge {
        // The raw scan names no repository: the `cwd` one decides.
        return Some(Found::new("`gh pr merge`".to_string(), None));
    }
    words
        .iter()
        .find(|w| w.contains("pulls/") && is_merge_endpoint(w))
        .map(|w| Found::new(format!("a request to `{w}`"), endpoint_repo(w)))
}

#[cfg(test)]
#[path = "egress_guard_merge_tests.rs"]
mod tests;
