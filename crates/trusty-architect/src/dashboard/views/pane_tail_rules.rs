//! The compiled patterns of `dashboard_mask.py`: `_ESC`, `_ARMOR`,
//! `_RULES` and `_B64`, as [`super::pyre`] node lists.
//!
//! Why: the masker ([`super::pane_tail_mask`]) runs these over every pane
//! tail; they are compiled once.
//! What: [`RX`] holds the escape pattern, the PEM armor, the ten shape rules
//! in `_RULES` order (each with its shape and replacement) and the base64
//! run; each character class is a function named for its bracket class.
//! Test: `pane_tail_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 3.

use std::sync::LazyLock;

use super::pyre::{Cls, MANY, Node, Pattern};
use crate::pystr::{is_space, is_word};

fn osc_body(c: char) -> bool {
    !matches!(c, '\x07' | '\x1b' | '\n')
}
fn csi_param(c: char) -> bool {
    ('\x30'..='\x3f').contains(&c)
}
fn csi_inter(c: char) -> bool {
    ('\x20'..='\x2f').contains(&c)
}
fn csi_final(c: char) -> bool {
    ('\x40'..='\x7e').contains(&c)
}
fn esc_final(c: char) -> bool {
    ('\x30'..='\x7e').contains(&c)
}
fn string_intro(c: char) -> bool {
    matches!(c, 'P' | 'X' | '^' | '_')
}
fn string_body(c: char) -> bool {
    c != '\x1b' && c != '\n'
}
fn armor_body(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || c == ' '
}
fn blank(c: char) -> bool {
    c == ' ' || c == '\t'
}
fn colon_eq(c: char) -> bool {
    c == ':' || c == '='
}
fn not_nl(c: char) -> bool {
    c != '\n'
}
fn bearer_value(c: char) -> bool {
    !is_space(c) && !matches!(c, '"' | '\'' | ',' | ';')
}
fn not_space(c: char) -> bool {
    !is_space(c)
}
/// `[A-Za-z0-9_\-]`.
fn tok(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}
fn word_ascii(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}
fn upper_digit(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}
fn alnum_dash(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-'
}
fn scheme(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')
}
fn userinfo(c: char) -> bool {
    !matches!(c, ':' | '@' | '/') && !is_space(c)
}
fn password(c: char) -> bool {
    c != '@' && !is_space(c)
}
fn quote(c: char) -> bool {
    c == '"' || c == '\''
}
/// `[\w.\-]`.
fn word_dot_dash(c: char) -> bool {
    is_word(c) || c == '.' || c == '-'
}
fn b64(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '+' || c == '/'
}
fn b64_eq(c: char) -> bool {
    b64(c) || c == '='
}

fn one(cls: Cls) -> Node {
    Node::Rep(cls, 1, 1)
}

/// `_ESC`.
fn esc() -> Pattern {
    let st = || vec![Node::Lit("\x1b\\")];
    Pattern {
        nodes: vec![Node::Alt(vec![
            vec![
                Node::Lit("\x1b]"),
                Node::Rep(osc_body, 0, MANY),
                Node::Opt(vec![Node::Alt(vec![vec![Node::Lit("\x07")], st()])]),
            ],
            vec![
                Node::Lit("\x1b["),
                Node::Rep(csi_param, 0, MANY),
                Node::Rep(csi_inter, 0, MANY),
                one(csi_final),
            ],
            vec![
                Node::Lit("\x1b"),
                one(string_intro),
                Node::Rep(string_body, 0, MANY),
                Node::Opt(st()),
            ],
            vec![
                Node::Lit("\x1b"),
                Node::Rep(csi_inter, 0, MANY),
                Node::Rep(esc_final, 0, 1),
            ],
        ])],
        groups: 0,
    }
}

/// `_ARMOR`: `-----(BEGIN|END) [A-Z0-9 ]{1,60}-----`.
fn armor() -> Pattern {
    Pattern {
        nodes: vec![
            Node::Lit("-----"),
            Node::Group(
                0,
                vec![Node::Alt(vec![
                    vec![Node::Lit("BEGIN")],
                    vec![Node::Lit("END")],
                ])],
            ),
            Node::Lit(" "),
            Node::Rep(armor_body, 1, 60),
            Node::Lit("-----"),
        ],
        groups: 1,
    }
}

/// One of `_RULES`: its shape, pattern and replacement (`Some(suffix)`
/// keeps group 1 then the mark then `suffix`; `None` replaces the match).
pub(crate) struct Rule {
    /// The shape the mark names.
    pub(crate) shape: &'static str,
    /// The pattern.
    pub(crate) pattern: Pattern,
    /// `Some(suffix)`: keep group 1, then the mark, then `suffix`.
    pub(crate) keep: Option<&'static str>,
}

fn rule(shape: &'static str, nodes: Vec<Node>, groups: usize, keep: Option<&'static str>) -> Rule {
    Rule {
        shape,
        pattern: Pattern { nodes, groups },
        keep,
    }
}

fn rules() -> Vec<Rule> {
    let sep = |n: Vec<Node>| {
        let mut v = n;
        v.extend([
            Node::Rep(blank, 0, MANY),
            one(colon_eq),
            Node::Rep(blank, 0, MANY),
        ]);
        v
    };
    let key_sep: Cls = |c| matches!(c, ' ' | '_' | '-');
    let dash_us: Cls = |c| matches!(c, '_' | '-');
    let s_ci: Cls = |c| super::pyre::ci('s', c);
    let keyword = Node::Alt(vec![
        vec![Node::LitI("secret")],
        vec![Node::LitI("token")],
        vec![
            Node::LitI("passw"),
            Node::Opt(vec![Node::LitI("or")]),
            Node::LitI("d"),
        ],
        vec![Node::LitI("pwd")],
        vec![
            Node::LitI("api"),
            Node::Rep(key_sep, 0, 1),
            Node::LitI("key"),
        ],
        vec![
            Node::LitI("access"),
            Node::Rep(dash_us, 0, 1),
            Node::LitI("key"),
        ],
        vec![
            Node::LitI("private"),
            Node::Rep(dash_us, 0, 1),
            Node::LitI("key"),
        ],
        vec![Node::LitI("credential"), Node::Rep(s_ci, 0, 1)],
        vec![Node::LitI("bearer")],
    ]);
    let jwt = vec![
        Node::Wb,
        Node::Lit("eyJ"),
        Node::Rep(tok, 1, MANY),
        Node::Lit("."),
        Node::Rep(tok, 1, MANY),
        Node::Lit("."),
        Node::Rep(tok, 0, MANY),
    ];
    let pousr: Cls = |c| "pousr".contains(c);
    let baprse: Cls = |c| "baprse".contains(c);
    vec![
        rule(
            "auth",
            vec![
                Node::Wb,
                Node::Group(
                    0,
                    sep(vec![
                        Node::Opt(vec![Node::LitI("proxy-")]),
                        Node::LitI("authorization"),
                    ]),
                ),
                Node::Rep(not_nl, 1, MANY),
            ],
            1,
            Some(""),
        ),
        rule(
            "bearer",
            vec![
                Node::Wb,
                Node::Group(0, vec![Node::LitI("bearer"), Node::Rep(blank, 1, MANY)]),
                Node::Rep(bearer_value, 1, MANY),
            ],
            1,
            Some(""),
        ),
        rule("jwt", jwt, 0, None),
        rule(
            "url-credentials",
            vec![
                Node::Wb,
                Node::Group(
                    0,
                    vec![
                        one(|c| c.is_ascii_alphabetic()),
                        Node::Rep(scheme, 0, 31),
                        Node::Lit("://"),
                    ],
                ),
                Node::Rep(userinfo, 1, 256),
                Node::Lit(":"),
                Node::Rep(password, 1, 512),
                Node::Lit("@"),
            ],
            1,
            Some("@"),
        ),
        rule(
            "gh-token",
            vec![
                Node::Wb,
                Node::Alt(vec![
                    vec![Node::Lit("gh"), one(pousr), Node::Lit("_")],
                    vec![Node::Lit("github_pat_")],
                ]),
                Node::Rep(word_ascii, 12, MANY),
            ],
            0,
            None,
        ),
        rule(
            "api-key",
            vec![
                Node::NotBehind(word_ascii),
                Node::Lit("sk-"),
                Node::Rep(tok, 12, MANY),
            ],
            0,
            None,
        ),
        rule(
            "aws-key",
            vec![Node::Alt(vec![
                vec![Node::Wb, Node::Lit("AKIA"), Node::Rep(tok, 12, MANY)],
                vec![
                    Node::Wb,
                    Node::Lit("ASIA"),
                    Node::Rep(upper_digit, 16, 16),
                    Node::Wb,
                ],
            ])],
            0,
            None,
        ),
        rule(
            "google-key",
            vec![Node::Wb, Node::Lit("AIza"), Node::Rep(tok, 35, 35)],
            0,
            None,
        ),
        rule(
            "slack-token",
            vec![
                Node::Wb,
                Node::Alt(vec![
                    vec![Node::Lit("xox"), one(baprse)],
                    vec![Node::Lit("xapp")],
                ]),
                Node::Lit("-"),
                Node::Rep(alnum_dash, 1, MANY),
            ],
            0,
            None,
        ),
        rule(
            "secret",
            vec![
                Node::Wb,
                Node::Group(
                    0,
                    sep(vec![
                        Node::Lazy(word_dot_dash, 0, 64),
                        keyword,
                        Node::Rep(word_dot_dash, 0, 64),
                        Node::Rep(quote, 0, 1),
                    ]),
                ),
                Node::Group(
                    1,
                    vec![Node::Alt(vec![
                        vec![Node::Quoted('"')],
                        vec![Node::Quoted('\'')],
                        vec![one(not_space), Node::Rep(not_nl, 0, MANY)],
                    ])],
                ),
            ],
            2,
            Some(""),
        ),
    ]
}

/// `_B64`: `(?<![A-Za-z0-9+/=])[A-Za-z0-9+/]{40,}={0,2}(?![A-Za-z0-9+/=])`.
fn b64_run() -> Pattern {
    Pattern {
        nodes: vec![
            Node::NotBehind(b64_eq),
            Node::Rep(b64, 40, MANY),
            Node::Rep(|c| c == '=', 0, 2),
            Node::NotAhead(b64_eq),
        ],
        groups: 0,
    }
}

/// Every pattern of the masker.
pub(crate) struct Compiled {
    /// `_ESC`.
    pub(crate) esc: Pattern,
    /// `_ARMOR`.
    pub(crate) armor: Pattern,
    /// `_RULES`, in order.
    pub(crate) rules: Vec<Rule>,
    /// `_B64`.
    pub(crate) b64: Pattern,
}

/// The masker's patterns, compiled once.
pub(crate) static RX: LazyLock<Compiled> = LazyLock::new(|| Compiled {
    esc: esc(),
    armor: armor(),
    rules: rules(),
    b64: b64_run(),
});
