//! `kill-session -a` read over the whole text of a command (#14510).
//!
//! Why: the end of all other sessions is refused as
//! `kill-server` is. Its target is often a substitution, and the segment
//! splitter cuts at a `|`, `;` or `&` in an unquoted one, so the `-a` and the
//! verb land in two pieces. `kill-server` takes no target and has no such form.
//! What: [`Walk::other_sessions`] writes each substitution as `$_` before it
//! splits the text, and judges only a `kill-session -a` in it. It adds
//! refusals to the walk around it and changes none of its results. What a
//! substitution runs is read as a command of its own. One that does not close
//! is noted, so the call runs and is logged.
//! Test: `tmux_kill_server_refuses_the_end_of_all_other_sessions`,
//! `tmux_kill_server_reads_no_option_out_of_a_substitution`,
//! `tmux_kill_server_judges_what_a_target_substitution_runs` (integration),
//! `an_unclosed_substitution_is_log_only_for_both_kills_14510`.

use super::super::super::super::architect_pane_parse::{
    Target, quote_escaped_semicolons, tmux_hits,
};
use super::super::super::super::continuation;
use super::super::super::super::floor_d4::program_positions;
use super::super::super::super::heredoc::{HeredocBodies, blank_spans};
use super::super::super::super::shell_lex::{WrappedCommand, wrapped_command};
use super::super::super::super::split_shell_segments_raw;
use super::super::{judge_hit, socket};
use super::{MAX_DEPTH, Walk, join, shell_text};
use crate::commands::hook_rewrite::is_env_assignment;

impl Walk<'_> {
    /// `Err` naming why a `kill-session -a` in `text` ends the sessions of the
    /// fleet's server; every other finding is noted.
    pub(super) fn other_sessions(&mut self, text: &str, depth: usize) -> Result<(), String> {
        // A command with no such word keeps the walk's result, its notes too.
        let bare: String = text.chars().filter(|c| !"'\"\\\n".contains(*c)).collect();
        if !bare.contains("kill-ses") {
            return Ok(());
        }
        if depth > MAX_DEPTH {
            self.note("it nests deeper than the guard reads");
            return Ok(());
        }
        let text = quote_escaped_semicolons(text);
        let bodies: Vec<(usize, usize)> = HeredocBodies::scan(&text)
            .bodies()
            .iter()
            .map(|b| b.span)
            .collect();
        let text = blank_spans(&text, &bodies);
        let text = continuation::joined(&text).unwrap_or(text);
        let Some((text, run)) = without_substitutions(&text) else {
            self.note("a substitution beside a tmux kill does not close");
            return Ok(());
        };
        for body in run {
            self.other_sessions(&body, depth + 1)?;
        }
        for segment in split_shell_segments_raw(&text) {
            let segment = segment.trim();
            if let WrappedCommand::Inner(inner) = wrapped_command(segment) {
                self.other_sessions(&inner, depth + 1)?;
                continue;
            }
            // The walk notes a command that does not parse.
            let Some(argv) = shlex::split(segment) else {
                continue;
            };
            let argv = detached_targets(argv);
            let positions = program_positions(&argv);
            let tmux = positions
                .iter()
                .find(|(at, p)| p.eq_ignore_ascii_case("tmux") && !is_env_assignment(&argv[*at]));
            if let Some(&(pos, _)) = tmux {
                self.ends_other_sessions(&argv, pos, depth)?;
            } else if let Some(inner) = shell_text(&argv, &positions) {
                self.other_sessions(&inner, depth + 1)?;
            }
        }
        Ok(())
    }

    /// Judge each `kill-session -a` of the tmux command at `pos`, and each
    /// command string among its arguments.
    fn ends_other_sessions(
        &mut self,
        argv: &[String],
        pos: usize,
        depth: usize,
    ) -> Result<(), String> {
        let argv = socket::explicit_argv(argv, pos, self.script, self.env);
        for hit in tmux_hits(&join(&argv).unwrap_or_default()) {
            if hit.verb != "kill-session" || !hit.targets.contains(&Target::Server) {
                continue;
            }
            match judge_hit(&hit, self.env, self.kills) {
                Ok(()) => {}
                Err(miss) if miss.fleet => return Err(miss.why),
                Err(miss) => self.note(miss.why),
            }
        }
        for word in argv.get(pos + 1..).unwrap_or_default() {
            if word.contains(char::is_whitespace) {
                self.other_sessions(word, depth + 1)?;
            }
        }
        Ok(())
    }
}

/// `argv` with an expanded value split from the `-t` of a `kill-session`
/// (`-t"$S" -a`), where the tmux reader would stop at the word.
fn detached_targets(argv: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len() + 1);
    let mut in_kill = false;
    for word in argv {
        let at = attached_expansion(&word).filter(|_| in_kill);
        match at {
            Some(at) => out.extend([word[..at].to_string(), word[at..].to_string()]),
            None => {
                in_kill |= is_session_kill(&word);
                out.push(word);
            }
        }
    }
    out
}

/// Whether `word` is `kill-session` or a short form tmux takes for it.
fn is_session_kill(word: &str) -> bool {
    word.len() >= "kill-ses".len() && "kill-session".starts_with(word)
}

/// Where the value starts in a `kill-session` option word that ends in `t`
/// and an attached value the shell expands (`-t$S`, `-at=$S`).
fn attached_expansion(word: &str) -> Option<usize> {
    let options = word.strip_prefix('-')?;
    let flags = options.find('t')?;
    let known = options[..flags].chars().all(|c| matches!(c, 'a' | 'C'));
    // Past the `-` and the `t`.
    let at = flags + 2;
    (known && word[at..].contains(['$', '`'])).then_some(at)
}

/// The mark of an open `case`, whose arms hold a `)` of their own.
const CASE: u8 = b'c';

/// `text` with each outermost `$(…)` and backtick span written as `$_` and its
/// comments left out, and the text each span runs; `None` when one does not
/// close.
///
/// What: one pass over the bytes with a stack of what is open, so a `)` in
/// quotes, in a comment or behind a `case` pattern closes nothing.
/// Test: as the module doc.
fn without_substitutions(text: &str) -> Option<(String, Vec<String>)> {
    let bytes = text.as_bytes();
    let (mut out, mut bodies) = (String::with_capacity(text.len()), Vec::new());
    // What is open, innermost last, each as the byte that closes it.
    let mut open: Vec<u8> = Vec::new();
    // Where the outermost substitution and its body start, and what was open.
    let mut outer: Option<(usize, usize, usize)> = None;
    let (mut copied, mut i) = (0, 0);
    while let Some(&byte) = bytes.get(i) {
        let top = open.last().copied();
        let code = !matches!(top, Some(b'"' | b'}'));
        let mut width = 1;
        let mut opens = None;
        match byte {
            b'\'' if top == Some(b'\'') => drop(open.pop()),
            _ if top == Some(b'\'') => {}
            b'\\' => width = 2,
            b'`' | b'"' if top == Some(byte) => drop(open.pop()),
            b'`' => opens = Some(b'`'),
            b'"' => open.push(b'"'),
            b'\'' if top != Some(b'"') => open.push(b'\''),
            b'$' if bytes.get(i + 1) == Some(&b'(') => {
                width = 2;
                opens = Some(b')');
            }
            b'$' if top != Some(b'"') && bytes.get(i + 1) == Some(&b'{') => {
                width = 2;
                open.push(b'}');
            }
            b'}' if top == Some(b'}') => drop(open.pop()),
            b'#' if code && starts_word(bytes, i) => {
                let end = text[i..].find('\n').map_or(text.len(), |n| i + n);
                if outer.is_none() {
                    out.push_str(&text[copied..i]);
                    copied = end;
                }
                i = end;
                continue;
            }
            b'(' if top == Some(b')') => open.push(b')'),
            b')' if top == Some(b')') => drop(open.pop()),
            b'c' if outer.is_some() && code && opens_case(text, i) => open.push(CASE),
            b'e' if top == Some(CASE) && starts_word(bytes, i) && text[i..].starts_with("esac") => {
                open.pop();
            }
            _ => {}
        }
        if let Some(close) = opens {
            outer.get_or_insert((i, i + width, open.len()));
            open.push(close);
        }
        i += width;
        if let Some((start, body, depth)) = outer
            && open.len() == depth
        {
            out.push_str(&text[copied..start]);
            out.push_str("$_");
            bodies.push(text[body..i - 1].to_string());
            copied = i;
            outer = None;
        }
    }
    if outer.is_some() {
        return None;
    }
    out.push_str(&text[copied..]);
    Some((out, bodies))
}

/// Whether byte `i` starts a word: at the start, behind a blank or an operator.
fn starts_word(bytes: &[u8], i: usize) -> bool {
    i == 0 || b" \t\n;&|()`".contains(&bytes[i - 1])
}

/// Whether a `case` command starts at byte `i`.
fn opens_case(text: &str, i: usize) -> bool {
    let head = text[..i].trim_end_matches([' ', '\t']);
    text[i..].starts_with("case ")
        && starts_word(text.as_bytes(), i)
        && (head.ends_with(['(', ';', '&', '|', '`', '\n'])
            || ["do", "then", "else"].iter().any(|w| head.ends_with(w)))
}
