//! The token shapes of `dashboard_mask.py` that `task_tag._secret_shape`
//! searches an `il` block value with: the PEM armor line and the rules
//! `jwt`, `url-credentials`, `gh-token`, `api-key`, `aws-key`,
//! `google-key` and `slack-token`.
//!
//! Why: a structured block that carries a credential is rejected, never
//! masked (#11133), and prose about secrets must still parse; the crate has
//! no regex engine (#9171 A1), so each pattern is a hand matcher.
//! What: [`secret_shape`] (the first shape found, in `_RULES` order after
//! the armor) over one search function per pattern. `\b` is Python's
//! Unicode word boundary ([`is_word`]); the `api-key` lookbehind and every
//! bracket class are ASCII, as in the source patterns. Each `{m,n}` run is
//! bounded by a character its class excludes, so the greedy run decides the
//! match without backtracking.
//! Source: the bundled `dashboard_mask.py` (`_ARMOR`, `_RULES`).
//! Test: `tag_block_matches_python`.
// #12471: W3d3 item b, the mask token shapes.

use crate::pystr::{is_space, is_word};

/// `task_tag.BLOCK_TOKEN_SHAPES` in `dashboard_mask._RULES` order.
pub const TOKEN_SHAPES: [&str; 7] = [
    "jwt",
    "url-credentials",
    "gh-token",
    "api-key",
    "aws-key",
    "google-key",
    "slack-token",
];

/// Why: `_secret_shape(value)`: the reason a block line is rejected.
/// What: `pem` when the armor pattern is found, else the first of
/// [`TOKEN_SHAPES`] whose pattern is found anywhere in `value`.
/// Test: `tag_block_matches_python`.
pub fn secret_shape(value: &str) -> Option<&'static str> {
    let t: Vec<char> = value.chars().collect();
    if search(&t, armor) {
        return Some("pem");
    }
    let rules: [fn(&[char], usize) -> bool; 7] = [
        jwt,
        url_credentials,
        gh_token,
        api_key,
        aws_key,
        google_key,
        slack_token,
    ];
    TOKEN_SHAPES
        .iter()
        .zip(rules)
        .find(|(_, rule)| search(&t, *rule))
        .map(|(s, _)| *s)
}

/// `rx.search(text)`: some start position matches.
fn search(t: &[char], at: fn(&[char], usize) -> bool) -> bool {
    (0..=t.len()).any(|i| at(t, i))
}

/// `\b` before a word character at `i`.
fn boundary(t: &[char], i: usize) -> bool {
    i == 0 || !is_word(t[i - 1])
}

fn lit(t: &[char], i: usize, s: &str) -> bool {
    let n = s.chars().count();
    t.get(i..i + n)
        .is_some_and(|r| r.iter().copied().eq(s.chars()))
}

/// The length of the run of `class` characters from `i`.
fn run(t: &[char], i: usize, class: impl Fn(char) -> bool) -> usize {
    t.get(i..)
        .map_or(0, |r| r.iter().take_while(|c| class(**c)).count())
}

fn alnum_(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn alnum_dash(c: char) -> bool {
    alnum_(c) || c == '-'
}

/// `-----(BEGIN|END) [A-Z0-9 ]{1,60}-----`.
fn armor(t: &[char], i: usize) -> bool {
    let s = if lit(t, i, "-----BEGIN ") {
        i + 11
    } else if lit(t, i, "-----END ") {
        i + 9
    } else {
        return false;
    };
    let n = run(t, s, |c| {
        c.is_ascii_uppercase() || c.is_ascii_digit() || c == ' '
    });
    (1..=60).contains(&n) && lit(t, s + n, "-----")
}

/// `\beyJ[A-Za-z0-9_\-]+\.[A-Za-z0-9_\-]+\.[A-Za-z0-9_\-]*`.
fn jwt(t: &[char], i: usize) -> bool {
    if !lit(t, i, "eyJ") || !boundary(t, i) {
        return false;
    }
    let a = run(t, i + 3, alnum_dash);
    let j = i + 3 + a;
    if a == 0 || t.get(j) != Some(&'.') {
        return false;
    }
    let b = run(t, j + 1, alnum_dash);
    b > 0 && t.get(j + 1 + b) == Some(&'.')
}

/// `\b([a-zA-Z][a-zA-Z0-9+.\-]{0,31}://)[^:@\s/]{1,256}:[^@\s]{1,512}@`.
fn url_credentials(t: &[char], i: usize) -> bool {
    if !t.get(i).is_some_and(char::is_ascii_alphabetic) || !boundary(t, i) {
        return false;
    }
    let n = run(t, i + 1, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')
    });
    let s = i + 1 + n;
    if n > 31 || !lit(t, s, "://") {
        return false;
    }
    let u = run(t, s + 3, |c| {
        c != ':' && c != '@' && c != '/' && !is_space(c)
    });
    let p0 = s + 3 + u + 1;
    if !(1..=256).contains(&u) || t.get(p0 - 1) != Some(&':') {
        return false;
    }
    let p = run(t, p0, |c| c != '@' && !is_space(c));
    (1..=512).contains(&p) && t.get(p0 + p) == Some(&'@')
}

/// `\b(?:gh[pousr]_|github_pat_)[A-Za-z0-9_]{12,}`.
fn gh_token(t: &[char], i: usize) -> bool {
    if !boundary(t, i) {
        return false;
    }
    let s = if lit(t, i, "gh")
        && t.get(i + 2).is_some_and(|c| "pousr".contains(*c))
        && t.get(i + 3) == Some(&'_')
    {
        i + 4
    } else if lit(t, i, "github_pat_") {
        i + 11
    } else {
        return false;
    };
    run(t, s, alnum_) >= 12
}

/// `(?<![A-Za-z0-9_])sk-[A-Za-z0-9_\-]{12,}`: an ASCII lookbehind, not `\b`.
fn api_key(t: &[char], i: usize) -> bool {
    lit(t, i, "sk-") && (i == 0 || !alnum_(t[i - 1])) && run(t, i + 3, alnum_dash) >= 12
}

/// `\bAKIA[A-Za-z0-9_\-]{12,}|\bASIA[0-9A-Z]{16}\b`.
fn aws_key(t: &[char], i: usize) -> bool {
    if !boundary(t, i) {
        return false;
    }
    if lit(t, i, "AKIA") && run(t, i + 4, alnum_dash) >= 12 {
        return true;
    }
    let upper = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit();
    lit(t, i, "ASIA") && run(t, i + 4, upper) >= 16 && t.get(i + 20).is_none_or(|c| !is_word(*c))
}

/// `\bAIza[0-9A-Za-z_\-]{35}`.
fn google_key(t: &[char], i: usize) -> bool {
    lit(t, i, "AIza") && boundary(t, i) && run(t, i + 4, alnum_dash) >= 35
}

/// `\b(?:xox[baprse]|xapp)-[A-Za-z0-9\-]+`.
fn slack_token(t: &[char], i: usize) -> bool {
    if !boundary(t, i) {
        return false;
    }
    let xox = lit(t, i, "xox") && t.get(i + 3).is_some_and(|c| "baprse".contains(*c));
    if !(xox || lit(t, i, "xapp")) {
        return false;
    }
    let s = i + 4;
    t.get(s) == Some(&'-') && run(t, s + 1, |c| c.is_ascii_alphanumeric() || c == '-') > 0
}
