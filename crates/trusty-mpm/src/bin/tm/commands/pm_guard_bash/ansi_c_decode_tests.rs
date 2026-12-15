//! Unit tests for the #9001 ANSI-C decoder (`ansi_c_decode.rs`).

use super::*;

fn text(command: &str) -> String {
    match decode_ansi_c(command) {
        Decoded::Text(t) => t,
        other => panic!("{command}: {other:?}"),
    }
}

/// Each supported escape decodes to the byte bash produces, re-quoted.
#[test]
fn decodes_each_supported_escape() {
    assert_eq!(text(r"grep -c $'\x1b' log"), "grep -c '\u{1b}' log");
    assert_eq!(text(r"$'\x74mux' kill-server"), "'tmux' kill-server");
    assert_eq!(text(r"$'\164mux' ls"), "'tmux' ls");
    assert_eq!(text(r"echo $'a\tb\e'"), "echo 'a\tb\u{1b}'");
    assert_eq!(text(r"echo $'it\'s'"), r"echo 'it'\''s'");
    assert_eq!(text(r"echo x$'\x2eenv'y"), "echo x'.env'y");
    assert_eq!(decode_ansi_c("grep -c 'x' log"), Decoded::Plain);
}

/// What bash decodes differently, or to a byte that moves segment cuts,
/// stays undecodable and is named.
#[test]
fn refuses_what_it_cannot_decode() {
    // Built with `format!` so no editor decodes the `\u` escape on write.
    let unicode = format!("$'{}u0074mux'", '\\');
    assert_eq!(
        decode_ansi_c(&format!("echo {unicode}")),
        Decoded::Undecodable(unicode.clone())
    );
    for (command, token) in [
        (r"echo $'\cA'", r"$'\cA'"),
        (r"echo $'\q'", r"$'\q'"),
        (r"echo $'\0'", r"$'\0'"),
        (r"echo $'\xff'", r"$'\xff'"),
        (r"echo $'a\nb'", r"$'a\nb'"),
        (r#"echo $"x""#, r#"$"x""#),
        (r"echo $'open", r"$'open"),
    ] {
        assert_eq!(
            decode_ansi_c(command),
            Decoded::Undecodable(token.into()),
            "{command}"
        );
    }
}

/// #8454: the lenient decode reads each refused escape as a space, `$"` as
/// `"`, and closes an unterminated quote, so the decodable rest is kept.
/// Critic round 2: it reads `\cX` and an ASCII `\u`/`\U` as bash does, and
/// drops a quote's text past a NUL.
#[test]
fn lenient_decode_reads_past_a_refused_escape() {
    for (command, lenient) in [
        (r"echo $'a\nb' $'\x73'", "echo 'a b' 's'"),
        (r"echo $'\cA'", "echo '\u{1}'"),
        (r"$'\u0073\U00000065nd' $'\u00e9'", "'send' ' 00e9'"),
        (r"$'ab\0cd\'ef' $'gh\c@ij' $'k\x00l'", "'ab' 'gh' 'k'"),
        (r#"$'\x73ent' $"x""#, r#"'sent' "x""#),
        (r"echo $'open", "echo 'open'"),
        ("echo hi", "echo hi"),
    ] {
        assert_eq!(decode_ansi_c_lenient(command), lenient, "{command}");
    }
}

/// A `$'` inside quotes, after a backslash, or after `$$` is no quote.
#[test]
fn leaves_a_quoted_dollar_quote_alone() {
    for command in [r#"echo "cost $'5'""#, r"echo '$'", r"echo \$'x'"] {
        assert_eq!(decode_ansi_c(command), Decoded::Plain, "{command}");
    }
    assert_eq!(text(r"echo $$ $'\x41'"), "echo $$ 'A'");
}

/// 🔴 REGRESSION (#10567 critic): a `$'` in a `#` comment is comment text to
/// bash, so it opens no quote that could swallow the next line. A `#` inside
/// a word starts no comment.
#[test]
fn a_quote_opened_in_a_comment_is_not_decoded_10567() {
    assert_eq!(decode_ansi_c("true # $'\ncat .\\env # '"), Decoded::Plain);
    assert_eq!(text("echo $'\\t' # $'\nx # '"), "echo '\t' # $'\nx # '");
    assert_eq!(text(r"echo a#b $'\x41'"), "echo a#b 'A'");
}

/// #10567 critic: a body holding a literal newline is not decoded, so the
/// #6660 refusal stands for it.
#[test]
fn a_body_holding_a_literal_newline_is_refused_10567() {
    assert_eq!(
        decode_ansi_c("echo $'a\nb'"),
        Decoded::Undecodable("$'a\nb'".into())
    );
}

/// The #6660 refusal names the token; other unclassifiable reasons are
/// unchanged; a classifiable command has none.
#[test]
fn the_refusal_names_the_token_it_cannot_decode() {
    let reason = unclassifiable_reason(r"grep -c $'\x1b' log").expect("refused");
    assert!(reason.starts_with(ANSI_C_QUOTING_REASON), "{reason}");
    assert!(reason.contains(r"`$'\x1b'`"), "{reason}");
    assert!(reason.contains("printf"), "{reason}");
    let unicode = format!("$'{}u0074'", '\\');
    let reason = unclassifiable_reason(&format!("echo {unicode}")).expect("refused");
    assert!(reason.contains(&format!("`{unicode}`")), "{reason}");
    assert_eq!(unclassifiable_reason("grep -c x log"), None);
    let wrapper = "sh -c \"git worktree remove 'unterminated\"";
    assert_eq!(
        unclassifiable_reason(wrapper).as_deref(),
        unclassifiable_command(wrapper)
    );
}
