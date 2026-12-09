//! Which Bash commands read GitHub issue text, for the PostToolUse scan.
//!
//! Why: split from `hook_issue_scan.rs` to keep both files under the SLOC
//! cap; this half is pure string matching with no I/O.
//! What: [`match_issue_read`] and the [`IssueTarget`] it returns.
//! Test: `issue_read_commands_match`, `other_commands_do_not_match`,
//! `repo_and_number_are_extracted` in `hook_issue_scan_tests.rs`.

use super::hook_rewrite::{shlex_words, strip_wrapper_prefix};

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

/// `command`'s simple commands, one script line at a time.
///
/// What: a newline or CR outside quotes ends a command like `;` does (#13110
/// review); `\` before a newline joins the lines, as in a shell.
/// Test: `issue_read_commands_match` (multi-line rows).
fn segments(command: &str, depth: usize) -> Vec<Vec<String>> {
    command_lines(command)
        .iter()
        .flat_map(|line| line_segments(line, depth))
        .collect()
}

/// `command` split at newlines and CRs outside single or double quotes.
fn command_lines(command: &str) -> Vec<String> {
    let (mut lines, mut cur) = (Vec::new(), String::new());
    let (mut single, mut double) = (false, false);
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if !single => {
                match chars.next() {
                    Some('\n') => {} // line continuation
                    Some(n) => {
                        cur.push(c);
                        cur.push(n);
                    }
                    None => cur.push(c),
                }
                continue;
            }
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '\n' | '\r' if !single && !double => {
                lines.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    lines.push(cur);
    lines
}

/// One line's words grouped into simple commands at `; | & ( ) < >` and
/// backticks; a word holding whitespace stays a word and is also re-lexed as
/// a script (`sh -c "gh issue view 1"`), its segments appended last.
fn line_segments(command: &str, depth: usize) -> Vec<Vec<String>> {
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
                if !piece.is_empty()
                    && let Some(last) = out.last_mut()
                {
                    last.push(std::mem::take(&mut piece));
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
