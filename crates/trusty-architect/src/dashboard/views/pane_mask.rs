//! `dashboard_pane.mask`: the `/api/pane` line masker.
//!
//! Why: pane text may hold secrets; every line `capture` returns passes
//! through these seven patterns before it leaves the process.
//! What: [`mask`] applies `_PATTERNS` in order, each as `re.sub` over the
//! line: a private key block (or its cut header) and header-style names,
//! `bearer`, secret-ish `NAME=value`, vendor token prefixes, JWTs and any
//! 32+ run of base64/hex characters holding 16+ that are not `-=_`.
//! Test: `pane_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 3.

use std::sync::LazyLock;

use super::pyre::{Budget, Cls, Exhausted, MANY, Match, Node, Pattern, ci_alpha, sub};
use crate::pystr::is_space;

/// The text a secret span becomes.
pub(crate) const REDACTED: &str = "<redacted>";

/// How a pattern's match is replaced.
enum Repl {
    /// The whole match becomes this text.
    Fixed(&'static str),
    /// `\1\2<redacted>`.
    KeepTwo,
}

fn any(_: char) -> bool {
    true
}
fn upper_space(c: char) -> bool {
    c.is_ascii_uppercase() || c == ' '
}
fn colon_eq(c: char) -> bool {
    c == ':' || c == '='
}
fn not_crlf(c: char) -> bool {
    c != '\r' && c != '\n'
}
fn not_space(c: char) -> bool {
    !is_space(c)
}
/// `(?i)[A-Za-z0-9_.-]`.
fn name_ci(c: char) -> bool {
    ci_alpha(c) || c.is_ascii_digit() || matches!(c, '_' | '.' | '-')
}
fn not_dq(c: char) -> bool {
    c != '"'
}
fn not_sq(c: char) -> bool {
    c != '\''
}
fn bare_value(c: char) -> bool {
    !is_space(c) && c != '"' && c != '\''
}
/// `[A-Za-z0-9_-]`.
fn tok(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}
/// `[A-Za-z0-9+/]`.
fn b64(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '+' || c == '/'
}
/// `[-=_]`.
fn filler(c: char) -> bool {
    matches!(c, '-' | '=' | '_')
}
/// `[A-Za-z0-9+/=_-]`.
fn b64_run(c: char) -> bool {
    b64(c) || filler(c)
}
fn one_of(set: &'static str) -> impl Fn(char) -> bool {
    move |c| set.contains(c)
}

const SP: Node = Node::Rep(is_space, 0, MANY);

/// `-----BEGIN [A-Z ]*PRIVATE KEY-----` and its `END` twin.
fn armor(word: &'static str) -> Vec<Node> {
    vec![
        Node::Lit(word),
        Node::Rep(upper_space, 0, MANY),
        Node::Lit("PRIVATE KEY-----"),
    ]
}

fn patterns() -> Vec<(Pattern, Repl)> {
    let pousr: Cls = |c| one_of("pousr")(c);
    let abprso: Cls = |c| one_of("abprso")(c);
    let mut pem = armor("-----BEGIN ");
    let mut end = vec![Node::Lazy(any, 0, MANY)];
    end.extend(armor("-----END "));
    pem.push(Node::Alt(vec![end, vec![Node::Rep(any, 0, MANY)]]));
    let keyword = Node::Alt(vec![
        vec![Node::LitI("key")],
        vec![Node::LitI("token")],
        vec![Node::LitI("secret")],
        vec![
            Node::LitI("passw"),
            Node::Opt(vec![Node::LitI("or")]),
            Node::LitI("d"),
        ],
        vec![Node::LitI("pwd")],
        vec![Node::LitI("credential")],
        vec![Node::LitI("auth")],
    ]);
    let sep = Node::Group(1, vec![SP, Node::Rep(colon_eq, 1, 1), SP]);
    let lookahead: Vec<Node> = (0..16)
        .flat_map(|_| [Node::Rep(filler, 0, MANY), Node::Rep(b64, 1, 1)])
        .collect();
    vec![
        (
            Pattern {
                nodes: pem,
                groups: 0,
            },
            Repl::Fixed(REDACTED),
        ),
        (
            Pattern {
                nodes: vec![
                    Node::Wb,
                    Node::Group(
                        0,
                        vec![Node::Alt(vec![
                            vec![
                                Node::Opt(vec![Node::LitI("proxy-")]),
                                Node::LitI("authorization"),
                            ],
                            vec![Node::LitI("x-api-key")],
                        ])],
                    ),
                    sep.clone(),
                    Node::Rep(not_crlf, 0, MANY),
                ],
                groups: 2,
            },
            Repl::KeepTwo,
        ),
        (
            Pattern {
                nodes: vec![
                    Node::Wb,
                    Node::LitI("bearer"),
                    Node::Rep(is_space, 1, MANY),
                    Node::Rep(not_space, 1, MANY),
                ],
                groups: 0,
            },
            Repl::Fixed("Bearer <redacted>"),
        ),
        (
            Pattern {
                nodes: vec![
                    Node::Wb,
                    Node::Group(
                        0,
                        vec![
                            Node::Rep(name_ci, 0, MANY),
                            keyword,
                            Node::Rep(name_ci, 0, MANY),
                        ],
                    ),
                    sep,
                    Node::Alt(vec![
                        vec![Node::Lit("\""), Node::Rep(not_dq, 0, MANY), Node::Lit("\"")],
                        vec![Node::Lit("'"), Node::Rep(not_sq, 0, MANY), Node::Lit("'")],
                        vec![Node::Rep(bare_value, 1, MANY)],
                    ]),
                ],
                groups: 2,
            },
            Repl::KeepTwo,
        ),
        (
            Pattern {
                nodes: vec![
                    Node::Wb,
                    Node::Alt(vec![
                        vec![Node::Lit("sk-")],
                        vec![Node::Lit("gh"), Node::Rep(pousr, 1, 1), Node::Lit("_")],
                        vec![Node::Lit("github_pat_")],
                        vec![Node::Lit("xox"), Node::Rep(abprso, 1, 1), Node::Lit("-")],
                        vec![Node::Lit("AKIA")],
                    ]),
                    Node::Rep(tok, 8, MANY),
                ],
                groups: 0,
            },
            Repl::Fixed(REDACTED),
        ),
        (
            Pattern {
                nodes: vec![
                    Node::Wb,
                    Node::Lit("eyJ"),
                    Node::Rep(tok, 1, MANY),
                    Node::Lit("."),
                    Node::Rep(tok, 1, MANY),
                    Node::Lit("."),
                    Node::Rep(tok, 0, MANY),
                ],
                groups: 0,
            },
            Repl::Fixed(REDACTED),
        ),
        (
            Pattern {
                nodes: vec![Node::Ahead(lookahead), Node::Rep(b64_run, 32, MANY)],
                groups: 0,
            },
            Repl::Fixed(REDACTED),
        ),
    ]
}

static PATTERNS: LazyLock<Vec<(Pattern, Repl)>> = LazyLock::new(patterns);

/// Why: `mask(text)`: one pane line with every secret-shaped span replaced
/// by `<redacted>`.
/// What: the seven `_PATTERNS` in order, each a `re.sub` over the text so
/// far, under one step [`Budget`] for the line. A line that spends it is
/// `<redacted>` whole: fail closed, where Python would backtrack for
/// minutes (a deliberate divergence).
/// Test: `pane_matches_python_goldens`, `a_key_run_line_finishes_and_is_redacted`,
/// `a_long_ruler_line_finishes_and_is_redacted`, `a_long_plain_line_stays_well_inside_the_budget`.
pub(crate) fn mask(text: &str) -> String {
    // See #12299: an exhausted budget redacts the line, never returns it.
    let b = Budget::for_chars(text.chars().count());
    mask_within(text, &b).unwrap_or_else(|Exhausted| REDACTED.to_owned())
}

/// [`mask`]'s seven substitutions, spending `b`.
fn mask_within(text: &str, b: &Budget) -> Result<String, Exhausted> {
    let mut out = text.to_owned();
    for (p, repl) in PATTERNS.iter() {
        out = sub(p, &out, b, |mt: &Match, t: &[char]| match repl {
            Repl::Fixed(s) => (*s).to_owned(),
            Repl::KeepTwo => format!("{}{}{REDACTED}", mt.group(t, 0), mt.group(t, 1)),
        })?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::pyre::{Budget, STEPS_PER_CHAR, finishes_within};
    use super::{mask, mask_within};

    #[test]
    fn a_ruler_passes_and_a_token_does_not() {
        assert_eq!(mask(&"-".repeat(40)), "-".repeat(40));
        assert_eq!(mask("x ghp_abcdefgh12345678"), "x <redacted>");
        assert_eq!(mask("API_TOKEN = 'a b' z"), "API_TOKEN = <redacted> z");
    }

    /// Ordinary pane text: prose, paths, flags, a hash, `NAME=value` pairs.
    const PLAIN: &str = "2026-12-03T07:08:12Z INFO build: compiling trusty-architect v0.1.0 \
        (/home/dev/src/crates/trusty-architect) --features=default key_count=12 \
        commit 3f9a2c1d8e7b6a5f4e3d2c1b0a9f8e7d6c5b4a3f token: <unset> \
        https://example.com/api/v1/items?page=2 [ok] 42 files, 0 errors; ";

    // See #12299: STEPS_PER_CHAR leaves ordinary text 4x headroom.
    #[test]
    fn a_long_plain_line_stays_well_inside_the_budget() {
        let line = PLAIN.repeat(100);
        let n = line.chars().count();
        let b = Budget::for_chars(n);
        let start = b.left();
        assert!(mask_within(&line, &b).is_ok());
        let per_char = (start - b.left()).div_ceil(n);
        eprintln!("pane steps per char: {per_char}");
        assert!(per_char * 4 <= STEPS_PER_CHAR, "{per_char} steps per char");
    }

    /// A JWT-shaped value after the run; pattern 6 runs after pattern 4.
    const JWT: &str = " eyJhbGciOiJub25l.eyJzdWIiOiJ0ZXN0In0.c2lnbmF0dXJl";
    /// A 40-character mixed-case base64 run; only pattern 7 masks it.
    const B64: &str = " Zm9vYmFyQmF6cXV4UXV1eHl6Wnl4d3Z1VHNycXBv";

    // See #12299: pattern 4 is cubic on a separator-less `key.` run.
    #[test]
    fn a_key_run_line_finishes_and_is_redacted() {
        let line = format!("{}{JWT}", "key.".repeat(5_000));
        let out = finishes_within(5, move || mask(&line));
        assert!(!out.contains("eyJ"), "{}", &out[..out.len().min(80)]);
        assert_eq!(out, "<redacted>");
    }

    // See #12299: pattern 7's lookahead is quadratic on a `-` ruler.
    #[test]
    fn a_long_ruler_line_finishes_and_is_redacted() {
        let line = format!("{}{B64}", "-".repeat(100_000));
        let out = finishes_within(5, move || mask(&line));
        assert!(!out.contains(B64.trim()), "{}", &out[..out.len().min(80)]);
        assert_eq!(out, "<redacted>");
    }
}
