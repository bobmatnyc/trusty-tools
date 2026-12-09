//! `_scan_shell` and `shlex.split` for the Bash rule (#12286).
//!
//! Why: the Bash allowlist reads the command the way the Python guard does:
//! first a scan that refuses unquoted operators and any substitution, then
//! `shlex.split` (POSIX mode, no comments) for the argv the rules match.
//! What: [`scan_shell`] returns the refusal word or `None`; [`split`] is
//! `shlex.split(cmd)` with its two `ValueError` messages.
//! Test: `split_matches_python_shlex`, `scan_matches_python`.

/// `_scan_shell(cmd)`: `substitution`, `shell operator`, `unterminated quote` or `None`.
pub(crate) fn scan_shell(cmd: &str) -> Option<&'static str> {
    let c: Vec<char> = cmd.chars().collect();
    let mut q: Option<char> = None;
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if q == Some('\'') {
            if ch == '\'' {
                q = None;
            }
        } else if ch == '\\' {
            i += 1;
        } else if ch == '`' || (ch == '$' && matches!(c.get(i + 1), Some('(' | '{'))) {
            return Some("substitution");
        } else if q == Some('"') {
            if ch == '"' {
                q = None;
            }
        } else if ch == '\'' || ch == '"' {
            q = Some(ch);
        } else if ";|&<>\n".contains(ch) {
            return Some("shell operator");
        }
        i += 1;
    }
    q.map(|_| "unterminated quote")
}

fn ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// The lexer state of `shlex.shlex.read_token` in POSIX mode.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Space,
    Word,
    Quote(char),
    Escape(char),
}

/// `shlex.split(cmd)` (`posix=True`, `comments=False`, `whitespace_split=True`).
///
/// # Errors
/// `No closing quotation` or `No escaped character`, as Python's `ValueError`.
pub(crate) fn split(cmd: &str) -> Result<Vec<String>, &'static str> {
    let mut out = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    let mut state = State::Space;
    for ch in cmd.chars() {
        match state {
            State::Space | State::Word if ws(ch) => {
                if state == State::Word || quoted {
                    out.push(std::mem::take(&mut token));
                    quoted = false;
                }
                state = State::Space;
            }
            State::Space | State::Word if ch == '\\' => state = State::Escape('a'),
            State::Space | State::Word if ch == '\'' || ch == '"' => state = State::Quote(ch),
            State::Space | State::Word => {
                token.push(ch);
                state = State::Word;
            }
            State::Quote(q) => {
                quoted = true;
                if ch == q {
                    state = State::Word;
                } else if ch == '\\' && q == '"' {
                    state = State::Escape(q);
                } else {
                    token.push(ch);
                }
            }
            State::Escape(back) => {
                // Inside "..." a backslash escapes only `"` and `\`.
                if back == '"' && ch != '\\' && ch != '"' {
                    token.push('\\');
                }
                token.push(ch);
                state = if back == 'a' {
                    State::Word
                } else {
                    State::Quote(back)
                };
            }
        }
    }
    match state {
        State::Quote(_) => Err("No closing quotation"),
        State::Escape(_) => Err("No escaped character"),
        State::Word => {
            out.push(token);
            Ok(out)
        }
        State::Space => {
            if quoted {
                out.push(token);
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_matches_python_shlex() {
        // Expected values printed by Python 3.14 `shlex.split`.
        let v = |s: &[&str]| s.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            split("a  'b c'd \"e\\\"f\\x\" ''").unwrap(),
            v(&["a", "b cd", "e\"f\\x", ""])
        );
        assert_eq!(
            split("a\\ b \\'c # d").unwrap(),
            v(&["a b", "'c", "#", "d"])
        );
        assert_eq!(split("x\u{a0}y\tz").unwrap(), v(&["x\u{a0}y", "z"]));
        assert_eq!(split("'' x").unwrap(), v(&["", "x"]));
        assert_eq!(split("'a"), Err("No closing quotation"));
        assert_eq!(split("a\\"), Err("No escaped character"));
        assert!(split("  ").unwrap().is_empty());
    }

    #[test]
    fn scan_matches_python() {
        assert_eq!(scan_shell("echo 'a;b' \"c|d\""), None);
        assert_eq!(scan_shell("echo a\\;b"), None);
        assert_eq!(scan_shell("echo \"$(x)\""), Some("substitution"));
        assert_eq!(scan_shell("echo '$(x)'"), None);
        assert_eq!(scan_shell("a && b"), Some("shell operator"));
        assert_eq!(scan_shell("echo \"x"), Some("unterminated quote"));
    }
}
