//! The owner-item text check `datg.py` runs on D and A items (#12294, freeze 2b2096bf06).
//!
//! Why: the owner found a shell command inline in an item and a title cut with
//! an ellipsis; `owner_item_check.py` refuses both, and `datg.py` calls it on
//! `add`/`update` of a decision or action.
//! What: a port of the part `datg.py` uses: [`refusal`] over the `title`,
//! `summary` and `detail` keys, built on [`inline_command`] (the five
//! patterns, matched by hand: the crate takes no `regex` dependency, see
//! `crate::il::guards::rx`), [`is_cmd_line`] and [`cut_end`]. Not ported:
//! `uncut`, and the `steps`/`options` fields (no datg verb carries them).
//! Test: `refusal_matches_owner_item_check`, `inline_command_finds_each_pattern`.

use super::error::{IlResult, invalid};
use super::json::Json;
use super::limits::{TITLE_MAX, py_or};
use crate::pystr::{collapse_space, is_space, is_word, strip};

/// `CMD_STRONG` less `trusty-[\w-]+` and the paths.
const STRONG: [&str; 14] = [
    "tm",
    "python",
    "python3",
    "node",
    "npm",
    "npx",
    "pnpm",
    "cargo",
    "brew",
    "kubectl",
    "docker",
    "security",
    "launchctl",
    "tmux",
];
/// `CMD_WEAK`.
const WEAK: [&str; 15] = [
    "git", "gh", "curl", "ssh", "scp", "claude", "sudo", "cd", "export", "uv", "pip", "pip3",
    "pytest", "make", "bash",
];
/// `INLINE_CLI` less `trusty-[\w-]+`.
const CLI: [&str; 39] = [
    "tm",
    "python",
    "python3",
    "node",
    "npm",
    "npx",
    "pnpm",
    "cargo",
    "brew",
    "kubectl",
    "docker",
    "security",
    "launchctl",
    "tmux",
    "git",
    "gh",
    "curl",
    "ssh",
    "scp",
    "claude",
    "sudo",
    "cd",
    "export",
    "uv",
    "pip",
    "pip3",
    "pytest",
    "make",
    "bash",
    "sh",
    "zsh",
    "cp",
    "mv",
    "rm",
    "cat",
    "chmod",
    "mkdir",
    "ln",
    "kill",
];
const GIT: [&str; 19] = [
    "status", "pull", "push", "fetch", "clone", "checkout", "switch", "commit", "diff", "log",
    "rebase", "merge", "reset", "stash", "worktree", "remote", "add", "branch", "tag",
];
const GH: [&str; 8] = [
    "pr", "issue", "run", "api", "auth", "repo", "release", "workflow",
];
const TM: [&str; 21] = [
    "start",
    "stop",
    "restart",
    "status",
    "doctor",
    "session",
    "sessions",
    "run",
    "install",
    "daemon",
    "attach",
    "resume",
    "send",
    "log",
    "logs",
    "hook",
    "wait",
    "generate",
    "supervisor",
    "config",
    "mcp",
];
const CLAUDE: [&str; 9] = [
    "setup-token",
    "mcp",
    "doctor",
    "update",
    "config",
    "install",
    "login",
    "logout",
    "-p",
];

fn at(c: &[char], i: usize) -> Option<char> {
    c.get(i).copied()
}
fn starts(c: &[char], i: usize, w: &str) -> bool {
    !w.is_empty()
        && w.chars()
            .enumerate()
            .all(|(k, ch)| at(c, i + k) == Some(ch))
}
fn starts_ci(c: &[char], i: usize, w: &str) -> bool {
    w.chars()
        .enumerate()
        .all(|(k, ch)| at(c, i + k).is_some_and(|x| x.to_ascii_lowercase() == ch))
}
fn run_of(c: &[char], i: usize, f: impl Fn(char) -> bool) -> usize {
    c[i.min(c.len())..].iter().take_while(|x| f(**x)).count()
}
fn word_dash(x: char) -> bool {
    is_word(x) || x == '-'
}
fn path_ch(x: char) -> bool {
    is_word(x) || matches!(x, '.' | '-' | '/')
}
fn tab(x: char) -> bool {
    x == ' ' || x == '\t'
}
/// `\b` at `i`.
fn boundary(c: &[char], i: usize) -> bool {
    let before = i > 0 && is_word(c[i - 1]);
    before != at(c, i).is_some_and(is_word)
}
/// `(?:/|~/|\./)`: the prefix length at `i`.
fn path_prefix(c: &[char], i: usize) -> Option<usize> {
    match at(c, i)? {
        '/' => Some(1),
        '~' | '.' if at(c, i + 1) == Some('/') => Some(2),
        _ => None,
    }
}
/// The whole string is in `words`, or is `trusty-[\w-]+`.
fn is_cli_word(s: &[char], words: &[&str]) -> bool {
    let t: String = s.iter().collect();
    words.contains(&t.as_str())
        || (t.len() > 7 && t.starts_with("trusty-") && s[7..].iter().all(|x| word_dash(*x)))
}

/// `CMD_STRONG.match(head)`.
fn strong(h: &[char]) -> bool {
    let t: String = h.iter().collect();
    let rest = |p: &str| {
        t.len() > p.len() && t.starts_with(p) && h[p.chars().count()..].iter().all(|x| path_ch(*x))
    };
    is_cli_word(h, &STRONG) || rest("./") || rest("../") || rest("scripts/")
}
fn weak(h: &[char]) -> bool {
    WEAK.contains(&h.iter().collect::<String>().as_str())
}

/// `^[ \t]*(\$[ \t]+)?(\S+)(?:[ \t]+(\S.*))?$`: `(dollar, head, rest)`.
fn cmd_parts(c: &[char]) -> Option<(bool, Vec<char>, Option<Vec<char>>)> {
    let lead = run_of(c, 0, tab);
    let dollar = at(c, lead) == Some('$') && at(c, lead + 1).is_some_and(tab);
    for with in [true, false] {
        if with && !dollar {
            continue;
        }
        let h0 = if with {
            lead + 1 + run_of(c, lead + 1, tab)
        } else {
            lead
        };
        let hl = run_of(c, h0, |x| !is_space(x));
        if hl == 0 {
            continue;
        }
        let e = h0 + hl;
        if e == c.len() {
            return Some((with, c[h0..e].to_vec(), None));
        }
        let k = e + run_of(c, e, tab);
        if k > e && at(c, k).is_some_and(|x| !is_space(x)) {
            return Some((with, c[h0..e].to_vec(), Some(c[k..].to_vec())));
        }
    }
    None
}

/// `is_cmd_line`: the line renders as a copy box on its own.
pub fn is_cmd_line(c: &[char]) -> bool {
    let Some((dollar, head, Some(rest))) = cmd_parts(c) else {
        return false;
    };
    let rest: Vec<char> = strip(&rest.iter().collect::<String>()).chars().collect();
    if dollar {
        return strong(&head) || weak(&head) || head.iter().all(|x| path_ch(*x));
    }
    let n = rest.len();
    if n >= 2
        && matches!(rest[n - 1], '.' | '?' | '!')
        && (rest[n - 2].is_ascii_alphanumeric() || rest[n - 2] == ')')
    {
        return false;
    }
    let flag = (0..n).any(|p| {
        rest[p] == '-'
            && (p == 0 || is_space(rest[p - 1]))
            && (at(&rest, p + 1).is_some_and(|x| x.is_ascii_alphabetic())
                || (at(&rest, p + 1) == Some('-')
                    && at(&rest, p + 2).is_some_and(|x| x.is_ascii_alphabetic())))
    });
    if flag {
        return strong(&head) || weak(&head);
    }
    let tok = |x: char| is_word(x) || matches!(x, '.' | '/' | '=' | '@' | '-');
    let words: Vec<&[char]> = rest.split(|x| *x == ' ').collect();
    strong(&head)
        && words.len() <= 3
        && words
            .iter()
            .all(|w| !w.is_empty() && w.iter().all(|x| tok(*x)))
}

/// `INLINE_ARG` after the CLI word ending at `e`.
fn inline_arg(c: &[char], e: usize) -> bool {
    let k = e + run_of(c, e, tab);
    if k == e {
        return false;
    }
    let ch = |i| at(c, i);
    let letter = |i| ch(i).is_some_and(|x: char| x.is_ascii_alphabetic());
    let nonsp = |i| ch(i).is_some_and(|x| !is_space(x));
    if ch(k) == Some('-') && (letter(k + 1) || (ch(k + 1) == Some('-') && letter(k + 2))) {
        return true;
    }
    if ch(k) == Some('~') {
        return true;
    }
    let dots = run_of(c, k, |x| x == '.').min(2);
    if ch(k + dots) == Some('/') && nonsp(k + dots + 1) {
        return true;
    }
    let r = run_of(c, k, |x| is_word(x) || x == '.' || x == '-');
    if r > 0 && ch(k + r) == Some('/') {
        return true;
    }
    let r = run_of(c, k, word_dash);
    r > 0
        && ch(k + r) == Some('.')
        && ["sh", "py", "toml", "json", "js"]
            .iter()
            .any(|x| starts(c, k + r + 1, x) && boundary(c, k + r + 1 + x.len()))
}

/// `INLINE_CMD` matches at `p`.
fn inline_cmd_at(c: &[char], p: usize) -> bool {
    if p > 0 && (path_ch(c[p - 1]) || c[p - 1] == '~') {
        return false;
    }
    let tok = run_of(c, p, |x| !tab(x) && !is_space(x));
    if is_cli_word(&c[p..p + tok], &CLI) && inline_arg(c, p + tok) {
        return true;
    }
    let Some(pre) = path_prefix(c, p) else {
        return false;
    };
    let body = &c[p + pre..p + tok.max(pre)];
    let Some(last) = body.iter().rposition(|x| *x == '/') else {
        return false;
    };
    let fin = &body[last + 1..];
    let script = fin.len() > 3
        && fin.ends_with(&['.', 's', 'h'])
        && fin.iter().all(|x| is_word(*x) || matches!(x, '.' | '-'));
    body.iter().all(|x| path_ch(*x)) && (is_cli_word(fin, &CLI) || script) && inline_arg(c, p + tok)
}

/// `LEAD_IN` (case-insensitive) matches at `p`.
fn lead_in_at(c: &[char], p: usize) -> bool {
    if !boundary(c, p) {
        return false;
    }
    let Some(w) = ["run", "type", "paste", "execute", "enter"]
        .iter()
        .find(|w| starts_ci(c, p, w) && boundary(c, p + w.len()))
    else {
        return false;
    };
    let s = p + w.len();
    let n = run_of(c, s, |x| !matches!(x, ':' | '\n' | '.' | '!' | '?'));
    if n > 40 || at(c, s + n) != Some(':') {
        return false;
    }
    let k = s + n + 1 + run_of(c, s + n + 1, tab);
    let cli = CLI
        .iter()
        .any(|w| starts_ci(c, k, w) && boundary(c, k + w.len()));
    let trusty = starts_ci(c, k, "trusty-")
        && (1..=run_of(c, k + 7, word_dash)).any(|n| boundary(c, k + 7 + n));
    let path = path_prefix(c, k).is_some_and(|pre| run_of(c, k + pre, path_ch) > 0);
    cli || trusty || path
}

/// `CLAUSE` at `p`: the positions where the clause body may start.
fn clause_starts(c: &[char], p: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if p == 0 {
        out.push(0);
    }
    let prev = p.checked_sub(1).map(|i| c[i]);
    let sp = run_of(c, p, tab);
    if prev.is_some_and(|x| matches!(x, '.' | ':' | ';' | '!' | '?')) && sp > 0 {
        out.push(p + sp);
    }
    if prev.is_some_and(|x| matches!(x, '.' | ':' | ';' | '!' | '?' | ')')) && boundary(c, p + sp) {
        for w in ["then", "and", "or"] {
            let e = p + sp + w.len();
            if starts(c, p + sp, w) && run_of(c, e, tab) > 0 {
                out.push(e + run_of(c, e, tab));
            }
        }
    }
    out
}

/// The `SCRIPT_START` body at `q`.
fn script_at(c: &[char], q: usize) -> bool {
    let Some(pre) = path_prefix(c, q) else {
        return false;
    };
    let s = q + pre;
    let r = run_of(c, s, path_ch);
    (s..s + r).any(|j| {
        word_dash(c[j])
            && at(c, j + 1) == Some('.')
            && ["sh", "bash", "zsh", "command", "py"]
                .iter()
                .any(|x| starts(c, j + 2, x) && boundary(c, j + 2 + x.len()))
    })
}

/// The `SHELL_START` body at `q`.
fn shell_at(c: &[char], q: usize) -> bool {
    let sub = |w: &str, list: &[&str]| {
        starts(c, q, w) && {
            let k = q + w.len() + run_of(c, q + w.len(), tab);
            k > q + w.len()
                && list
                    .iter()
                    .any(|s| starts(c, k, s) && boundary(c, k + s.chars().count()))
        }
    };
    let shell = [
        "sudo",
        "bash",
        "sh",
        "zsh",
        "python3",
        "python",
        "launchctl",
    ]
    .iter()
    .any(|w| {
        let k = q + w.len() + run_of(c, q + w.len(), tab);
        starts(c, q, w) && k > q + w.len() && at(c, k).is_some_and(|x| !is_space(x))
    });
    shell || sub("git", &GIT) || sub("gh", &GH) || sub("tm", &TM) || sub("claude", &CLAUDE)
}

/// `SUDO` matches at `p`.
fn sudo_at(c: &[char], p: usize) -> bool {
    let k = p + 4 + run_of(c, p + 4, tab);
    (p == 0 || !word_dash(c[p - 1]))
        && starts(c, p, "sudo")
        && k > p + 4
        && run_of(c, k, path_ch) > 0
}

/// `CODE_RE.sub("\x00", text)`: fenced and backticked spans become one NUL.
fn blank_code(t: &[char]) -> Vec<char> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if starts(t, i, "```") {
            let mut s = i + 3 + run_of(t, i + 3, tab);
            let h = run_of(t, s, |x| is_word(x) || x == '+' || x == '-');
            if at(t, s + h) == Some('\n') {
                s += h + 1;
            }
            if let Some(e) = (s..t.len()).find(|&j| starts(t, j, "```")) {
                out.push('\0');
                i = e + 3;
                continue;
            }
        }
        if t[i] == '`' {
            let n = run_of(t, i + 1, |x| x != '`' && x != '\n');
            if n > 0 && at(t, i + 1 + n) == Some('`') {
                out.push('\0');
                i += n + 2;
                continue;
            }
        }
        out.push(t[i]);
        i += 1;
    }
    out
}

/// `inline_command`: the first command-like span the page would not box, folded and cut to 40 characters.
pub fn inline_command(text: &str) -> Option<String> {
    if strip(text).is_empty() {
        return None;
    }
    let all = blank_code(&text.chars().collect::<Vec<_>>());
    for line in all.split(|x| *x == '\n') {
        if is_cmd_line(line) {
            continue;
        }
        let n = line.len();
        let hit = (0..n)
            .find(|&p| inline_cmd_at(line, p))
            .or_else(|| (0..n).find(|&p| lead_in_at(line, p)))
            .or_else(|| {
                (0..=n).find(|&p| {
                    clause_starts(line, p)
                        .into_iter()
                        .any(|q| script_at(line, q))
                })
            })
            .or_else(|| {
                (0..=n).find(|&p| {
                    clause_starts(line, p)
                        .into_iter()
                        .any(|q| shell_at(line, q))
                })
            })
            .or_else(|| (0..n).find(|&p| sudo_at(line, p)));
        if let Some(p) = hit {
            return Some(
                collapse_space(&line[p..].iter().collect::<String>())
                    .chars()
                    .take(40)
                    .collect(),
            );
        }
    }
    None
}

/// `cut_end`: the stripped text ends in `…` or `...`.
pub fn cut_end(text: &str) -> bool {
    let t = strip(text);
    t.ends_with('…') || t.ends_with("...")
}

/// Why: D and A items reach the owner, who reads no cut titles and runs no inline commands.
/// What: `owner_item_check.refusal` over `(field, text)` pairs in the order
/// `title`, `summary`, `detail`: the first broken rule's one-line reason.
/// Test: `refusal_matches_owner_item_check`.
pub fn refusal(fields: &[(&str, &str)]) -> Option<String> {
    for (field, text) in fields {
        if matches!(*field, "title" | "summary") && cut_end(text) {
            return Some(format!(
                "{field} ends in an ellipsis (a cut text); write the whole {field}, or shorten it at a word and put the rest in the detail"
            ));
        }
        if let Some(span) = inline_command(text) {
            return Some(format!(
                "{field} holds a command outside a copy block: \"{span}\" (put it alone in a ``` fenced block)"
            ));
        }
    }
    None
}

/// Why: `datg.py` refuses (never fits) a D or A text the owner would read cut or with an inline command.
/// What: `check_owner_text(pre, a)`: for `D`/`A` only, a title over
/// [`TITLE_MAX`] or holding a newline, then [`refusal`] over the string
/// `title`, `summary` and `detail` keys of the op.
/// Test: `check_owner_text_refuses_d_and_a_only`.
///
/// # Errors
/// `Invalid` with `datg.py`'s message.
pub fn check_owner_text(pre: char, a: &Json) -> IlResult<()> {
    if !matches!(pre, 'D' | 'A') {
        return Ok(());
    }
    let t = strip(&py_or(a.get("title"))).to_owned();
    let n = t.chars().count();
    if n > TITLE_MAX || t.contains('\n') {
        return invalid(format!(
            "title is {n} chars or holds a newline, over the {TITLE_MAX}-char one-line cap; write a shorter title (a cut title is refused)"
        ));
    }
    let fields: Vec<(&str, &str)> = ["title", "summary", "detail"]
        .into_iter()
        .filter_map(|k| a.get(k).and_then(Json::as_str).map(|v| (k, v)))
        .collect();
    match refusal(&fields) {
        Some(why) => invalid(why),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_owner_text_refuses_d_and_a_only() {
        let long = Json::parse(&format!("{{\"title\":\"{}\"}}", "x".repeat(121))).expect("op");
        let e = check_owner_text('D', &long).expect_err("long D title");
        assert!(
            e.to_string()
                .starts_with("title is 121 chars or holds a newline"),
            "{e}"
        );
        assert!(check_owner_text('T', &long).is_ok());
        let cut = Json::parse("{\"title\":\"Pick a path\\u2026\"}").expect("op");
        assert!(check_owner_text('A', &cut).is_err());
        assert!(check_owner_text('G', &cut).is_ok());
    }

    #[test]
    fn inline_command_finds_each_pattern() {
        for (text, want) in [
            ("use cargo --release here", Some("cargo --release here")),
            ("Run: tm doctor please", Some("Run: tm doctor please")),
            (
                "Done. ./scripts/fix.sh after",
                Some("./scripts/fix.sh after"),
            ),
            ("git status", Some("git status")),
            ("ask them to sudo reboot", Some("sudo reboot")),
            ("use `cargo build --release` here", None),
            ("```\ncargo build --release\n```", None),
            ("cargo build --release", None),
            ("Pick the faster path.", None),
            ("a catalog -x item", None),
        ] {
            assert_eq!(inline_command(text).as_deref(), want, "{text}");
        }
    }

    #[test]
    fn refusal_matches_owner_item_check() {
        assert_eq!(
            refusal(&[("title", "Pick a path...")]).as_deref(),
            Some(
                "title ends in an ellipsis (a cut text); write the whole title, or shorten it at a word and put the rest in the detail"
            )
        );
        assert!(
            refusal(&[("detail", "Then run: cargo test -p x now.")])
                .is_some_and(|r| r.starts_with("detail holds a command"))
        );
        assert_eq!(
            refusal(&[("title", "Which colour?"), ("detail", "plain words")]),
            None
        );
    }
}
