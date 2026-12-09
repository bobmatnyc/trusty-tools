//! `tm hook` PostToolUse branch: scan GitHub issue text an agent read through Bash.
//!
//! Why: the `tm issue` read paths scan issue text in Rust (#13110), but an
//! agent can also read it with raw `gh issue view`, `gh issue list` or
//! `gh api .../issues/...`. Claude Code hands the hook that Bash result after
//! the tool ran; the hook cannot change it, but it can add context the agent
//! sees right after the result. This module is that advisory banner.
//! What: [`post_tool_use_response`] matches the Bash command against the read
//! shapes in [`match_issue_read`], scans `tool_response.stdout` with
//! [`issue_scan::scan_fields`], logs new findings with
//! [`issue_scan::record_hits`], and returns the one
//! `hookSpecificOutput` JSON object for stdout. Every session is scanned,
//! main thread and subagents alike. Every failure returns `None`: the tool
//! result is never blocked and stdout never gets partial JSON.
//! Test: `hook_issue_scan_tests.rs`; end to end through the binary in
//! `tests/tm_hook_issue_scan.rs`.

use std::path::PathBuf;

use serde_json::Value;
use trusty_mpm::core::issue_scan::{self, FieldHit, IssueRead, ScanError};

use super::hook_rewrite::{shlex_words, strip_wrapper_prefix};

/// Repo recorded when the command names none (`gh issue list` in a checkout).
pub(crate) const UNKNOWN_REPO: &str = "<unknown-repo>";

/// Issue number recorded when the command names none; GitHub never issues `#0`.
pub(crate) const UNKNOWN_ISSUE: u64 = 0;

/// The `source` every hook-scanned log line carries.
const SOURCE: &str = "hook";

/// Most characters of `additionalContext`; Claude Code caps it at 10,000.
pub(crate) const CONTEXT_CAP_CHARS: usize = 9_000;

/// Largest stdout split into JSON fields; past it, stdout is one field.
const JSON_SPLIT_CAP_BYTES: usize = 1024 * 1024;

/// Deepest `sh -c "<script>"` nesting the matcher re-lexes.
const MAX_NESTING: usize = 2;

/// What an issue-reading command names: the verb, and repo and number if given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IssueTarget {
    /// `gh issue view`, `gh api`, `tm issue next`, ...
    pub verb: String,
    /// `owner/repo`, when the command names it.
    pub repo: Option<String>,
    /// Issue number, when the command names it.
    pub issue: Option<u64>,
}

/// The stdout `tm hook` prints for this PostToolUse payload, if any.
///
/// Why: the hook's one advisory channel for issue text read through Bash.
/// What: resolves the framework root only when something matched, runs
/// [`response_in`], and turns a panic into `None` plus a stderr line, so the
/// observer and daemon POST that follow in `tm hook` still run.
/// Test: `a_panicking_scan_is_caught_and_prints_nothing`,
/// `a_planted_issue_read_prints_one_json_object_and_still_posts`.
pub(crate) fn post_tool_use_response(payload: Option<&Value>, session_id: &str) -> Option<String> {
    catch_quietly(|| {
        let deps = Deps {
            root: &super::issue::injection::scan_root,
            scan: &issue_scan::scan_fields,
        };
        response_in(&deps, payload, session_id)
    })
}

/// Run `f`; a panic becomes `None` and one stderr line (#13110: fail-open).
///
/// Test: `a_panicking_scan_is_caught_and_prints_nothing`.
pub(crate) fn catch_quietly(f: impl FnOnce() -> Option<String>) -> Option<String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(out) => out,
        Err(_) => {
            eprintln!("tm hook: issue-scan panicked; tool result passed through unscanned");
            None
        }
    }
}

/// The framework-root lookup and the scanner, injected so tests reach every arm.
pub(crate) struct Deps<'a> {
    /// Framework root for the log; called only after a hit.
    pub root: &'a dyn Fn() -> Option<PathBuf>,
    /// The field scanner; [`issue_scan::scan_fields`] in production.
    pub scan: &'a ScanFn,
}

/// Signature of [`issue_scan::scan_fields`].
pub(crate) type ScanFn = dyn Fn(&[(String, &str)]) -> Result<Vec<FieldHit>, ScanError>;

/// [`post_tool_use_response`] with its dependencies injected.
///
/// What: `None` unless the payload is a Bash call whose command reads issue
/// text, `tool_response.stdout` is a non-empty string, and a rule matched.
/// Scan, log and root failures go to stderr only.
/// Test: `a_planted_comment_in_comments_output_yields_one_banner_object`,
/// `clean_real_payloads_yield_nothing`, `malformed_payloads_yield_nothing`,
/// `a_scan_error_yields_nothing`.
pub(crate) fn response_in(
    deps: &Deps<'_>,
    payload: Option<&Value>,
    session_id: &str,
) -> Option<String> {
    let payload = payload?;
    if payload.get("tool_name").and_then(Value::as_str) != Some("Bash") {
        return None;
    }
    let command = payload.pointer("/tool_input/command")?.as_str()?;
    let target = match_issue_read(command)?;
    let stdout = payload.pointer("/tool_response/stdout")?.as_str()?;
    if stdout.trim().is_empty() {
        return None;
    }
    let owned = stdout_fields(stdout);
    let fields: Vec<(String, &str)> = owned.iter().map(|(k, v)| (k.clone(), v.as_str())).collect();
    let hits = match (deps.scan)(&fields) {
        Ok(hits) => hits,
        Err(e) => {
            eprintln!("tm hook: {e}; `{}` output was not scanned", target.verb);
            return None;
        }
    };
    if hits.is_empty() {
        return None;
    }
    let root = (deps.root)();
    let repo = target.repo.clone().unwrap_or_else(|| UNKNOWN_REPO.into());
    let reader = reader_of(payload, session_id);
    let read = IssueRead {
        root: root.as_deref(),
        repo: &repo,
        issue: target.issue.unwrap_or(UNKNOWN_ISSUE),
        source: SOURCE,
        reader: &reader,
    };
    let guarded = issue_scan::record_hits(&read, &hits);
    for w in &guarded.warnings {
        eprintln!("tm hook: {w}");
    }
    let banner = guarded.banner?;
    Some(context_json(&context_text(&banner, &target)))
}

/// The session id, prefixed `<agent_type>@` inside a subagent.
///
/// Why: PostToolUse carries `agent_type` only inside a subagent (#13110
/// step 0), so the log names the agent when it can.
/// Test: `the_reader_names_the_subagent_type_when_present`.
fn reader_of(payload: &Value, session_id: &str) -> String {
    match payload.get("agent_type").and_then(Value::as_str) {
        Some(agent) if !agent.is_empty() => format!("{agent}@{session_id}"),
        _ => session_id.to_string(),
    }
}

/// The banner, a note when repo or number is unknown, capped in length.
///
/// Test: `an_unparsed_repo_and_number_are_marked_unknown`,
/// `the_context_is_capped_below_the_claude_code_limit`.
pub(crate) fn context_text(banner: &str, target: &IssueTarget) -> String {
    let mut text = banner.to_string();
    if target.repo.is_none() || target.issue.is_none() {
        text.push_str(&format!(
            "\n(`{}` names no repo or issue number; `{UNKNOWN_REPO}` and `#{UNKNOWN_ISSUE}` mark the unknown part.)",
            target.verb
        ));
    }
    cap_chars(&text, CONTEXT_CAP_CHARS)
}

/// `text` cut to at most `cap` characters, with a marker when cut.
fn cap_chars(text: &str, cap: usize) -> String {
    const MARK: &str = " ... [truncated]";
    if text.chars().count() <= cap {
        return text.to_string();
    }
    let keep = cap.saturating_sub(MARK.chars().count());
    let mut out: String = text.chars().take(keep).collect();
    out.push_str(MARK);
    out
}

/// The single JSON object Claude Code reads from a PostToolUse hook's stdout.
///
/// Test: `a_planted_comment_in_comments_output_yields_one_banner_object`.
pub(crate) fn context_json(context: &str) -> String {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": context,
        }
    })
    .to_string()
}

/// The fields to scan: JSON string leaves by path, else all of stdout.
///
/// Why: `gh ... --json body,comments` escapes newlines, which hides the
/// line-start rules; the decoded leaves restore them. Non-tty
/// `gh issue view --comments` prints comments only, with no body, and is
/// scanned as one `stdout` field.
/// Test: `json_output_is_split_into_string_leaves`,
/// `clean_real_payloads_yield_nothing`.
pub(crate) fn stdout_fields(stdout: &str) -> Vec<(String, String)> {
    let trimmed = stdout.trim_start();
    if stdout.len() <= JSON_SPLIT_CAP_BYTES
        && (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(value) = serde_json::from_str::<Value>(stdout)
    {
        let mut out = Vec::new();
        string_leaves(&value, String::new(), &mut out);
        return out;
    }
    vec![("stdout".to_string(), stdout.to_string())]
}

fn string_leaves(value: &Value, path: String, out: &mut Vec<(String, String)>) {
    match value {
        Value::String(s) => out.push((
            if path.is_empty() {
                "stdout".into()
            } else {
                path
            },
            s.clone(),
        )),
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                string_leaves(v, format!("{path}[{i}]"), out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                string_leaves(v, p, out);
            }
        }
        _ => {}
    }
}

/// The issue read `command` performs, if it is one of the scanned shapes.
///
/// Why: the hook sees every Bash call; only issue reads are scanned.
/// What: lexes the command, splits it at shell operators, re-lexes a quoted
/// `sh -c` script, and matches each segment for `gh issue view|list`,
/// `gh api` with an `issues` or `comments` path segment, and
/// `tm issue next|epic|board|audit`. The first match wins. `gh api graphql`
/// is not matched.
/// Test: `issue_read_commands_match`, `other_commands_do_not_match`,
/// `repo_and_number_are_extracted`.
pub(crate) fn match_issue_read(command: &str) -> Option<IssueTarget> {
    segments(command, 0)
        .iter()
        .find_map(|seg| match_segment(seg))
}

/// `command`'s words grouped into simple commands at `; | & ( ) < >` and
/// backticks; a word holding whitespace stays a word and is also re-lexed as
/// a script (`sh -c "gh issue view 1"`), its segments appended last.
fn segments(command: &str, depth: usize) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![Vec::new()];
    let mut nested = Vec::new();
    for word in shlex_words(command) {
        if word.chars().any(char::is_whitespace) {
            if depth < MAX_NESTING {
                nested.extend(segments(&word, depth + 1));
            }
            if let Some(last) = out.last_mut() {
                last.push(word);
            }
            continue;
        }
        let mut piece = String::new();
        for c in word.chars() {
            if matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>' | '`') {
                if !piece.is_empty() {
                    if let Some(last) = out.last_mut() {
                        last.push(std::mem::take(&mut piece));
                    }
                }
                out.push(Vec::new());
            } else {
                piece.push(c);
            }
        }
        if !piece.is_empty()
            && let Some(last) = out.last_mut()
        {
            last.push(piece);
        }
    }
    out.extend(nested);
    out.retain(|s| !s.is_empty());
    out
}

/// Flags that take a value, so their value is not read as a positional.
const VALUE_FLAGS: &[&str] = &[
    "-R",
    "--repo",
    "--json",
    "-q",
    "--jq",
    "-t",
    "--template",
    "-L",
    "--limit",
    "-S",
    "--search",
    "-s",
    "--state",
    "-l",
    "--label",
    "-a",
    "--assignee",
    "-A",
    "--author",
    "-m",
    "--milestone",
    "--mention",
    "--app",
    "-X",
    "--method",
    "-f",
    "--raw-field",
    "-F",
    "--field",
    "-H",
    "--header",
    "--input",
    "-p",
    "--preview",
    "--hostname",
    "--cache",
];

/// Positional words after index `from`, skipping flags and their values.
fn positionals(words: &[String], from: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = from;
    while i < words.len() {
        let w = words[i].as_str();
        if w.starts_with('-') && w.len() > 1 {
            i += if VALUE_FLAGS.contains(&w) { 2 } else { 1 };
            continue;
        }
        out.push(w);
        i += 1;
    }
    out
}

/// The `-R`/`--repo` value in `words`, either spelling.
fn repo_flag(words: &[String]) -> Option<String> {
    words.iter().enumerate().find_map(|(i, w)| {
        if w == "-R" || w == "--repo" {
            words.get(i + 1).cloned()
        } else {
            w.strip_prefix("--repo=").map(str::to_string)
        }
    })
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Shell words that may precede a simple command's program in a segment.
const LEADING_KEYWORDS: &[&str] = &[
    "{", "!", "if", "then", "elif", "else", "do", "while", "until",
];

/// The match for one simple command, judged at its program word only, past
/// shell keywords and wrappers (`env`, `sudo`, `FOO=1`); so `git commit -m
/// "gh issue view"` is not a read.
fn match_segment(words: &[String]) -> Option<IssueTarget> {
    let lead = words
        .iter()
        .take_while(|w| LEADING_KEYWORDS.contains(&w.as_str()))
        .count();
    let at = lead + strip_wrapper_prefix(&words[lead..])?;
    match basename(words.get(at)?) {
        "gh" => match_gh(words, at + 1),
        "tm" | "trusty-mpm" => match_tm(words, at + 1),
        _ => None,
    }
}

fn match_gh(words: &[String], from: usize) -> Option<IssueTarget> {
    let pos = positionals(words, from);
    match pos.as_slice() {
        ["issue", verb @ ("view" | "list"), rest @ ..] => {
            let (url_repo, issue) = rest.first().map_or((None, None), |a| issue_ref(a));
            Some(IssueTarget {
                verb: format!("gh issue {verb}"),
                repo: repo_flag(words).or(url_repo),
                issue: if *verb == "view" { issue } else { None },
            })
        }
        ["api", endpoint, ..] => api_target(endpoint),
        _ => None,
    }
}

fn match_tm(words: &[String], from: usize) -> Option<IssueTarget> {
    let pos = positionals(words, from);
    match pos.as_slice() {
        [
            "issue",
            verb @ ("next" | "epic" | "board" | "audit"),
            rest @ ..,
        ] => Some(IssueTarget {
            verb: format!("tm issue {verb}"),
            repo: repo_flag(words),
            issue: rest
                .iter()
                .find_map(|a| a.trim_start_matches('#').parse().ok()),
        }),
        _ => None,
    }
}

/// Repo and number from `123`, `#123` or an issue URL.
fn issue_ref(arg: &str) -> (Option<String>, Option<u64>) {
    if let Ok(n) = arg.trim_start_matches('#').parse::<u64>() {
        return (None, Some(n));
    }
    let path = arg
        .strip_prefix("https://github.com/")
        .or_else(|| arg.strip_prefix("http://github.com/"));
    match path.map(|p| p.split('/').collect::<Vec<_>>()).as_deref() {
        Some([owner, repo, "issues", n, ..]) => (Some(format!("{owner}/{repo}")), n.parse().ok()),
        _ => (None, None),
    }
}

/// A `gh api` endpoint with an `issues` or `comments` segment.
fn api_target(endpoint: &str) -> Option<IssueTarget> {
    let path = endpoint.trim_start_matches('/');
    let path = path.split('?').next().unwrap_or(path);
    let segs: Vec<&str> = path.split('/').collect();
    let at = segs
        .iter()
        .position(|s| *s == "issues" || *s == "comments")?;
    let named = |s: &str| !s.is_empty() && !s.starts_with('{') && !s.starts_with(':');
    let repo = match segs.as_slice() {
        ["repos", owner, repo, ..] if named(owner) && named(repo) => {
            Some(format!("{owner}/{repo}"))
        }
        _ => None,
    };
    let issue = (segs[at] == "issues")
        .then(|| segs.get(at + 1).and_then(|n| n.parse().ok()))
        .flatten();
    Some(IssueTarget {
        verb: "gh api".into(),
        repo,
        issue,
    })
}

#[cfg(test)]
#[path = "hook_issue_scan_tests.rs"]
mod hook_issue_scan_tests;
