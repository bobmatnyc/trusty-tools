//! Decoding of live `$'…'` (ANSI-C) quotes, for the rules that must name or
//! see through them (#9001).
//!
//! Why: `shlex` cannot decode `$'…'`, so [`super::unclassifiable_command`]
//! refuses every command that carries one (#6660). Two refusals built on that
//! answer misled the reader. The #8902 Architect pane floor classed
//! `grep -c $'\x1b' log` as an unresolvable tmux command, though it names no
//! tmux at all, and neither refusal said which token it could not read.
//! What: [`decode_ansi_c`] rewrites each live `$'…'` quote as the single-quoted
//! literal bash would produce, so a caller can judge what the command spells
//! (`$'\x74mux'` reads as `'tmux'`). [`unclassifiable_reason`] is the #6660
//! refusal text with the offending token named.
//! FAIL-CLOSED: decoding covers only escapes whose result is one printable or
//! tab/escape-class ASCII byte. `\u`, `\U`, `\c`, an unknown escape, a NUL, a
//! byte above 0x7f, a newline or carriage return, `$"…"` and an unterminated
//! quote all return [`Decoded::Undecodable`], which every caller refuses.
//! Test: `ansi_c_decode_tests.rs`.

use serde_json::Value;

use super::{ANSI_C_QUOTING_REASON, unclassifiable_command};

/// Longest token text a refusal quotes.
const TOKEN_CHARS: usize = 60;

/// What [`decode_ansi_c`] found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decoded {
    /// No live `$'…'` or `$"…"` quote.
    Plain,
    /// The command with every live `$'…'` rewritten as a `'…'` literal.
    Text(String),
    /// The first token the decoder will not read.
    Undecodable(String),
}

/// Rewrite every live `$'…'` quote in `command` as the literal it decodes to.
///
/// Why: see the module doc. A rule that decodes can judge the program a quote
/// spells instead of refusing the whole command blind.
/// What: walks `command` tracking `'…'`, `"…"` and backslash escapes, as bash
/// reads them; a `$'` outside both quotes opens an ANSI-C quote. `$$` is the
/// PID, not a quote opener. A `#` at an unquoted word start opens a comment
/// that runs to the newline and is copied as written (#10567). A body holding
/// a literal newline is undecodable. The decoded text is re-quoted with
/// `'…'`, a `'` in it spelled `'\''`.
/// Test: `decodes_each_supported_escape`, `refuses_what_it_cannot_decode`,
/// `leaves_a_quoted_dollar_quote_alone`,
/// `a_quote_opened_in_a_comment_is_not_decoded_10567`,
/// `a_body_holding_a_literal_newline_is_refused_10567`.
pub(crate) fn decode_ansi_c(command: &str) -> Decoded {
    match rewrite(command, false) {
        Err(tok) => Decoded::Undecodable(tok),
        Ok(Some(text)) => Decoded::Text(text),
        Ok(None) => Decoded::Plain,
    }
}

/// [`decode_ansi_c`] that never refuses: it also reads `\cX` and an ASCII
/// `\u`/`\U` escape, drops a quote's text past a NUL as bash does, reads each
/// other escape it would refuse as a space, `$"` as `"`, and closes an
/// unterminated quote at the end.
///
/// Why (#8454 S3 critic rounds 1 and 2): the egress guard must still judge the
/// decodable quotes of a command that also carries a refused one, or one
/// undecodable `$'hi\n'` hides a decodable `$'…\x73lack.com'`; and it must
/// read `$'\u0073endmail'` and `$'sendmail\0'` as the `sendmail` bash runs.
/// What: the [`decode_ansi_c`] walk in lenient mode; `command` unchanged when
/// it holds no live quote.
/// Test: `lenient_decode_reads_past_a_refused_escape`,
/// `bash_egress_denies_ansi_c_beside_an_undecodable_quote`.
pub(crate) fn decode_ansi_c_lenient(command: &str) -> String {
    match rewrite(command, true) {
        Ok(Some(text)) => text,
        // The lenient walk never refuses; `Err` keeps the raw text to judge.
        Ok(None) | Err(_) => command.to_owned(),
    }
}

/// The [`decode_ansi_c`] walk: `Ok(None)` when no live quote is found, `Err`
/// with the refused token unless `lenient`.
fn rewrite(command: &str, lenient: bool) -> Result<Option<String>, String> {
    let chars: Vec<char> = command.chars().collect();
    let (mut out, mut found, mut i) = (String::new(), false, 0);
    let (mut single, mut double) = (false, false);
    // #10567: bash opens a comment only at an unquoted word start.
    let mut word_start = true;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let starts_word = std::mem::replace(&mut word_start, false);
        if single {
            single = c != '\'';
        } else if c == '\\' {
            out.push(c);
            out.extend(next);
            i += 2;
            continue;
        } else if double {
            double = c != '"';
        } else if c == '#' && starts_word {
            // #10567: a comment runs to the newline; a `$'` in it is text.
            let end = chars[i..]
                .iter()
                .position(|&ch| ch == '\n')
                .map_or(chars.len(), |n| i + n);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        } else if c == '$' && next == Some('$') {
            out.push_str("$$");
            i += 2;
            continue;
        } else if c == '$' && next == Some('"') {
            if !lenient {
                return Err(token(&chars[i..], '"'));
            }
            // #8454: lenient reads `$"…"` as `"…"`.
            found = true;
            i += 1;
            continue;
        } else if c == '$' && next == Some('\'') {
            let Some((text, len)) = ansi_c_body(&chars[i + 2..], lenient) else {
                return Err(token(&chars[i..], '\''));
            };
            out.push('\'');
            out.push_str(&text.replace('\'', "'\\''"));
            out.push('\'');
            found = true;
            i += 2 + len;
            continue;
        } else {
            single = c == '\'';
            double = c == '"';
            word_start = matches!(
                c,
                ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>'
            );
        }
        out.push(c);
        i += 1;
    }
    Ok(found.then_some(out))
}

/// The #6660 refusal for `command`, naming the `$'…'` token when that is the
/// cause (#9001).
///
/// Why: the bare #6660 text says the guard cannot decode `$'…'` but not which
/// token, so an agent with several quotes cannot tell what to rewrite.
/// What: [`unclassifiable_command`]'s reason; for the ANSI-C reason, plus the
/// first live `$'…'`/`$"…"` token and the `printf` route for a control byte.
/// Test: `the_refusal_names_the_token_it_cannot_decode`.
pub(crate) fn unclassifiable_reason(command: &str) -> Option<String> {
    let reason = unclassifiable_command(command)?;
    if reason != ANSI_C_QUOTING_REASON {
        return Some(reason.to_string());
    }
    let named = match decode_ansi_c(command) {
        Decoded::Undecodable(tok) => tok,
        Decoded::Text(_) | Decoded::Plain => match first_quote(command) {
            Some(tok) => tok,
            None => return Some(reason.to_string()),
        },
    };
    Some(format!(
        "{reason} The token it cannot decode is `{named}`. For a control byte, pass it \
         through printf instead: `grep -c \"$(printf '\\033')\" <file>`."
    ))
}

/// The hook payload with the live `$'…'` quotes of its command decoded.
///
/// Why: #10567 P9 — every rule reads the command through `shlex`, which
/// mangles `$'…'`, so the #6660 floor refused each such command, even
/// `echo $'a\tb'`. Judging the decoded text lets every rule see the program,
/// paths and targets bash sees, instead of refusing them all blind.
/// What: when `tool_input.command` decodes ([`Decoded::Text`]) to a text
/// [`unclassifiable_command`] accepts, the decoded text replaces it. Any
/// other payload is returned unchanged, so an undecodable or unterminated
/// quote still meets the #6660 refusal. A command that opens a
/// here-document is not decoded: bash leaves `$'…'` in a body as written.
/// Test: `pm_guard_allows_ansi_c_quoting_p9_10567`,
/// `pm_guard_still_refuses_what_ansi_c_quoting_spells_10567`.
pub(crate) fn with_ansi_c_decoded(mut payload: Value) -> Value {
    let decoded = payload
        .pointer("/tool_input/command")
        .and_then(Value::as_str)
        .filter(|command| !command.contains("<<"))
        .and_then(|command| match decode_ansi_c(command) {
            Decoded::Text(text) if unclassifiable_command(&text).is_none() => Some(text),
            _ => None,
        });
    if let Some(text) = decoded
        && let Some(slot) = payload.pointer_mut("/tool_input/command")
    {
        *slot = Value::String(text);
    }
    payload
}

/// The first live `$'…'` token of `command`, as written.
fn first_quote(command: &str) -> Option<String> {
    let chars: Vec<char> = command.chars().collect();
    let (mut single, mut double, mut i) = (false, false, 0);
    while i < chars.len() {
        let c = chars[i];
        if single {
            single = c != '\'';
        } else if c == '\\' {
            i += 1;
        } else if double {
            double = c != '"';
        } else if c == '$' && chars.get(i + 1) == Some(&'\'') {
            return Some(token(&chars[i..], '\''));
        } else {
            single = c == '\'';
            double = c == '"';
        }
        i += 1;
    }
    None
}

/// The token starting at `rest[0]` (`$` then the opening quote), up to and
/// including the closing `quote`, truncated to [`TOKEN_CHARS`].
fn token(rest: &[char], quote: char) -> String {
    let mut end = rest.len();
    let mut i = 2;
    while i < rest.len() {
        if rest[i] == '\\' {
            i += 2;
            continue;
        }
        if rest[i] == quote {
            end = i + 1;
            break;
        }
        i += 1;
    }
    let text: String = rest[..end.min(rest.len())].iter().collect();
    if text.chars().count() > TOKEN_CHARS {
        format!("{}…", text.chars().take(TOKEN_CHARS).collect::<String>())
    } else {
        text
    }
}

/// Decode an ANSI-C body up to its closing `'`: the text and the number of
/// chars consumed, closing quote included. `None` fails closed. `lenient`
/// reads [`lenient_escape`], drops the text past a NUL, reads each refused
/// escape as a space and closes an unterminated body.
fn ansi_c_body(body: &[char], lenient: bool) -> Option<(String, usize)> {
    let (mut out, mut i, mut nul) = (String::new(), 0, false);
    loop {
        let Some(c) = body.get(i) else {
            return lenient.then_some((out, body.len()));
        };
        match c {
            '\'' => return Some((out, i + 1)),
            // #10567: a literal line break in a body fails closed, as `\n` does.
            '\n' | '\r' if !lenient => return None,
            '\\' => {
                let rest = &body[i + 1..];
                let decoded = if lenient {
                    lenient_escape(rest)
                } else {
                    escape(rest)
                };
                // #8454 S3 critic round 2: bash drops a quote's text past a NUL.
                nul |= lenient && decoded.is_some_and(|(byte, _)| byte == 0);
                // #9001: NUL truncates in bash; a newline would move segment cuts.
                let byte = decoded
                    .map(|(byte, _)| byte)
                    .filter(|&b| b != 0 && b <= 0x7f && b != b'\n' && b != b'\r');
                let len = decoded.map_or(1.min(body.len() - i - 1), |(_, len)| len);
                match byte {
                    Some(byte) if !nul => out.push(char::from(byte)),
                    None if !lenient => return None,
                    None if !nul => out.push(' '),
                    _ => {}
                }
                i += 1 + len;
            }
            c => {
                if !nul {
                    out.push(*c);
                }
                i += 1;
            }
        }
    }
}

/// [`escape`], plus what only the lenient walk reads: `\cX` as bash's control
/// byte, and `\u`/`\U` when the code point is ASCII (#8454 S3 critic round 2).
fn lenient_escape(rest: &[char]) -> Option<(u8, usize)> {
    let max = match rest.first()? {
        'c' => {
            // `\c'` leaves the quote's close alone; `\c\` is left refused.
            let x = rest.get(1).filter(|x| !matches!(x, '\'' | '\\'))?;
            let byte = match x {
                '?' => 0x7f,
                x => u8::try_from(x.to_ascii_uppercase()).ok()? & 0x1f,
            };
            return Some((byte, 2));
        }
        'u' => 4,
        'U' => 8,
        _ => return escape(rest),
    };
    let digits: String = rest[1..]
        .iter()
        .take(max)
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    let value = u32::from_str_radix(&digits, 16).ok()?;
    let byte = u8::try_from(value).ok().filter(u8::is_ascii)?;
    Some((byte, 1 + digits.len()))
}

/// One escape after its backslash: the byte and the chars it used.
fn escape(rest: &[char]) -> Option<(u8, usize)> {
    let simple = match rest.first()? {
        'a' => Some(0x07),
        'b' => Some(0x08),
        'e' | 'E' => Some(0x1b),
        'f' => Some(0x0c),
        'n' => Some(b'\n'),
        'r' => Some(b'\r'),
        't' => Some(b'\t'),
        'v' => Some(0x0b),
        '\\' => Some(b'\\'),
        '\'' => Some(b'\''),
        '"' => Some(b'"'),
        '?' => Some(b'?'),
        _ => None,
    };
    if let Some(byte) = simple {
        return Some((byte, 1));
    }
    let (radix, from, max) = match rest[0] {
        'x' => (16, 1, 2),
        '0'..='7' => (8, 0, 3),
        _ => return None,
    };
    let digits: String = rest[from..]
        .iter()
        .take(max)
        .take_while(|c| c.is_digit(radix))
        .collect();
    let value = u32::from_str_radix(&digits, radix).ok()?;
    Some((u8::try_from(value).ok()?, from + digits.len()))
}

#[cfg(test)]
#[path = "ansi_c_decode_tests.rs"]
mod tests;
