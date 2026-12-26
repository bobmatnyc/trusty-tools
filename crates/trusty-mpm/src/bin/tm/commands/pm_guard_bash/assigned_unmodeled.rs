//! Shell forms that change a variable's value, or how its expansion splits,
//! in ways the assignment readers do not follow (#13887).
//!
//! Why: [`Assigned`] resolves a destination through the literal values a
//! command assigns. A `cd` resets `PWD`; `unset`, `local` and `env -u` empty a
//! name; arrays, element assignments and name references hold values the
//! reader does not model; a value with a blank or an `IFS` character splits
//! into several words; an append in a loop, a zsh `repeat` or a function
//! body runs more than once; `printf
//! -vNAME` assigns from input. #13941: a `trap` handler or an alias body runs
//! any number of times, and one the guard cannot read (`assigned_handler.rs`)
//! may change any name; `${NAME:=word}` and its kin assign inside a word; a
//! `source` / `.` file and zsh glob-qualifier code (`assigned_qualifier.rs`)
//! run text the guard never reads. A write through such a name was judged by
//! a value the shell does not use.
//! What: [`Unmodeled::note`] reads each line's words as the scan passes, and
//! [`Assigned::finish_unmodeled`] settles them once the command is read:
//! each form marks the name unreadable, which the destination rules refuse.
//! A name the command does not assign is left as it is: it is already
//! unread. A mark only adds refusals.
//! Test: `pm_guard_trust_anchor_work_dir_tests.rs`
//! (`a_variable_the_shell_resets_or_removes_is_unread_13887`,
//! `a_variable_word_splitting_can_split_is_unread_13887`,
//! `an_array_or_nameref_variable_is_unread_13887`,
//! `a_repeated_append_or_attached_printf_is_unread_13887`,
//! `an_append_in_a_function_or_zsh_repeat_is_unread_13887`,
//! `an_assignment_in_a_trap_handler_is_unread_13941`,
//! `an_assignment_in_an_alias_body_is_unread_13941`,
//! `a_default_assignment_in_a_word_is_unread_13941`,
//! `a_sourced_file_leaves_every_assigned_name_unread_13941`,
//! `a_redirect_before_a_source_word_is_skipped_13941`,
//! `ordinary_trap_alias_and_dot_words_keep_their_verdict_13941`);
//! `pm_guard_assigned_dest_tests.rs`
//! (`an_array_split_or_removed_destination_is_refused_13887`).

use std::collections::BTreeSet;

use super::{Assigned, handler, is_shell_name, qualifier};
use crate::commands::pm_guard_bash::bash_tokens::is_redirect_prefix;
use crate::commands::pm_guard_bash::split_heredoc_bodies;

/// What the lines of one command do to names beyond assigning them.
#[derive(Debug, Default)]
pub(super) struct Unmodeled {
    /// Names `unset`, `local`, `declare`, `typeset` or `env -u` empties.
    emptied: BTreeSet<String>,
    /// Names an array, element, name-reference or looped append sets.
    unread: BTreeSet<String>,
    /// Names `printf -vNAME` sets from input.
    input: BTreeSet<String>,
    /// A `cd`, `pushd` or `popd` runs, which sets `PWD` and `OLDPWD`.
    dir_changed: bool,
    /// A loop, `repeat` or function body may have begun, so an assignment
    /// after it may run again.
    in_loop: bool,
    /// The names `for` loops take, which each pass sets afresh.
    loop_names: BTreeSet<String>,
    /// #13941: a `source` / `.` file or a handler the guard cannot read runs,
    /// which may assign any name.
    sourced: bool,
    /// #13972: a `source` / `.` of [`Self::sourced`] whose word is one word to
    /// the shell, not the tail of a quoted one.
    source_runs: bool,
    /// #13972: a trap or alias body in command position that the guard
    /// cannot prove leaves the directory as it was (`unseen_dir.rs`).
    handler_unseen: bool,
    /// #13972: an `eval` in command position runs text the guard may not read.
    eval: bool,
}

/// The builtins that declare or empty the names after them.
const DECLARERS: [&str; 4] = ["local", "declare", "typeset", "unset"];

/// #13941: the words after which the next word is in command position.
const COMMAND_STARTERS: [&str; 10] = [
    "then", "do", "else", "elif", "if", "while", "until", "!", "time", "builtin",
];

/// #13941: the precommand modifiers after which, past their option words,
/// the next word is still in command position; `-` is zsh's.
const PRECOMMANDS: [&str; 6] = ["command", "builtin", "noglob", "nocorrect", "time", "-"];

/// #13941: the inherited names unseen code may change, which the destination
/// rules otherwise read as the session's own.
const UNSEEN_ENV: [&str; 5] = ["PWD", "OLDPWD", "HOME", "TMPDIR", "PATH"];

/// `word` without the `;`, parentheses and braces a blank split leaves on it.
fn bare(word: &str) -> &str {
    word.trim_matches(|c| matches!(c, ';' | '(' | ')' | '{' | '}'))
}

impl Unmodeled {
    /// Read one line's `words`; `marks` is each word with its quoted
    /// characters read as `\u{1}` ([`line_marks`]), when the line lexes.
    pub(super) fn note(&mut self, words: &[String], marks: Option<&[String]>) {
        for (at, raw) in words.iter().enumerate() {
            // #13941: a zsh function body may be glued to its name.
            let glued = raw
                .split_once("(){")
                .filter(|(name, _)| !name.contains('='));
            let word = bare(glued.map_or(raw.as_str(), |(_, body)| body));
            if let Some((name, _)) = glued.and(word.split_once('=')) {
                self.unread.insert(name.trim_end_matches('+').to_owned());
            }
            let rest = &words[at + 1..];
            // #13972 fix round 2: a word whose every `;&|)` is quoted (`"(A3d)."`)
            // is one word to the shell, so its tail is no command.
            let op = |w: &str| w.contains([';', '&', '|', ')']);
            let own = !op(raw) || marks.and_then(|m| m.get(at)).is_none_or(|m| op(m));
            // #13887: a function body runs once per call, with no `do`.
            if raw.contains("()")
                || (raw == "(" && rest.first().is_some_and(|w| w.starts_with(')')))
            {
                self.in_loop = true;
            }
            // #13941: `${NAME:=word}` assigns wherever the word sits.
            self.note_default_assignments(raw);
            // #13941: a `source` / `.` file runs text the guard never reads.
            if sources_a_file(words, at) {
                self.sourced = true;
                // #13972: unseen code, whatever its operand.
                self.source_runs |= own;
            }
            // #13972: AC6 counts an `eval` as unseen code.
            self.eval |= own && runs_in_command_position(words, at, &["eval"]);
            let handler = own && runs_in_command_position(words, at, &["trap", "alias"]);
            match word {
                "cd" | "pushd" | "popd" => self.dir_changed = true,
                // #13941: a handler runs before each command or at each signal.
                "trap" => {
                    // #13972: `trap - NAME` resets the trap; it has no body.
                    let first = rest.iter().find(|w| *w != "--");
                    let reset = first.is_some_and(|w| w == "-");
                    let mut operands = rest.iter().filter(|w| !w.starts_with('-'));
                    if let Some(body) = operands.next() {
                        self.note_body(body);
                        // #13972: a handler body that may change directory.
                        self.handler_unseen |=
                            handler && !reset && !unseen::handler_body_is_clear(body);
                    }
                    if !raw.ends_with([';', '&', '|', ')']) {
                        let words = rest.iter().take_while(|w| !is_operator_token(w)).collect();
                        for body in handler::trap_bodies(words, |w: &&String| w.as_str()) {
                            self.note_code(body);
                        }
                    }
                }
                // #13941: an alias body runs at each use of its name; a body may
                // end in `;`, so only a separate operator ends the command.
                "alias" => {
                    for operand in rest.iter().take_while(|w| !is_operator_token(w)) {
                        if let Some((_, body)) = operand.split_once('=') {
                            self.note_code(body);
                            // #13972: an alias body that may change directory.
                            self.handler_unseen |= handler && !unseen::handler_body_is_clear(body);
                        }
                    }
                }
                // #13887: zsh `repeat`, short `for`/`while` and `function`
                // repeat a body that has no `do`.
                "do" | "function" | "repeat" | "while" | "until" | "select" | "foreach" => {
                    self.in_loop = true;
                }
                "for" => {
                    self.in_loop = true;
                    let name = rest.first().map(|w| bare(w));
                    if let Some(name) = name.filter(|name| is_shell_name(name)) {
                        self.loop_names.insert(name.to_owned());
                    }
                }
                "env" => self.note_env(rest),
                "printf" => {
                    let attached = rest.first().and_then(|w| w.strip_prefix("-v"));
                    if let Some(name) = attached.filter(|name| is_shell_name(name)) {
                        self.input.insert(name.to_owned());
                    }
                }
                _ if DECLARERS.contains(&word) && !raw.ends_with(';') => self.note_declared(rest),
                _ => self.note_assignment(word),
            }
        }
    }

    /// #13941: a `trap` handler or alias `body`, which runs any number of
    /// times: every name it assigns, appends to, declares or empties is
    /// unread, and the rest of it is read as a loop body.
    /// Test: `an_assignment_in_a_trap_handler_is_unread_13941`,
    /// `an_assignment_in_an_alias_body_is_unread_13941`.
    fn note_body(&mut self, body: &str) {
        let words = super::line_words(body);
        let mut inner = Self {
            in_loop: true,
            ..Self::default()
        };
        inner.note(&words, line_marks(body, &words).as_deref());
        for word in &words {
            let Some((left, _)) = bare(word).split_once('=') else {
                continue;
            };
            let left = left.trim_end_matches('+');
            let name = left.split_once('[').map_or(left, |(name, _)| name);
            if is_shell_name(name) {
                self.unread.insert(name.to_owned());
            }
        }
        self.unread.extend(inner.unread);
        self.unread.extend(inner.emptied);
        self.unread.extend(inner.input);
        self.dir_changed |= inner.dir_changed;
        self.sourced |= inner.sourced;
    }

    /// #13941: [`Self::note_body`], and a body that runs code the guard cannot
    /// read counts as a sourced file.
    /// Test: `an_alias_body_the_guard_cannot_read_leaves_assigned_names_unread`.
    fn note_code(&mut self, body: &str) {
        self.note_body(body);
        self.sourced |= handler::runs_unread_code(body);
    }

    /// #13941: each `${NAME:=word}`, `${NAME=word}` or zsh `${NAME::=word}`
    /// in `word` assigns `NAME`, so the name is unread; zsh flags
    /// (`${(P)NAME:=word}`) are skipped.
    /// Test: `a_default_assignment_in_a_word_is_unread_13941`.
    fn note_default_assignments(&mut self, word: &str) {
        for (at, _) in word.match_indices("${") {
            let mut after = &word[at + 2..];
            if let Some(flags) = after.strip_prefix('(') {
                after = flags.split_once(')').map_or("", |(_, rest)| rest);
            }
            let end = after
                .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
                .unwrap_or(after.len());
            let (name, op) = after.split_at(end);
            if [":=", "=", "::="].iter().any(|form| op.starts_with(form)) && is_shell_name(name) {
                self.unread.insert(name.to_owned());
            }
        }
    }

    /// The operands of a declaring builtin, up to the end of its command.
    fn note_declared(&mut self, rest: &[String]) {
        let mut unread = false;
        for raw in rest {
            let word = raw.trim_end_matches(';');
            if word.starts_with('-') {
                // `-n` names a reference; `-a`, `-A` an array.
                unread |= word.contains(['n', 'a', 'A']);
            } else {
                match word.split_once('=') {
                    Some((name, value)) => {
                        let name = name.trim_end_matches('+');
                        if unread && is_shell_name(name) {
                            self.unread.insert(name.to_owned());
                            // The referenced name is read through this one.
                            if is_shell_name(value) {
                                self.unread.insert(value.to_owned());
                            }
                        }
                    }
                    None if is_shell_name(word) => {
                        let set = if unread {
                            &mut self.unread
                        } else {
                            &mut self.emptied
                        };
                        set.insert(word.to_owned());
                    }
                    None => {}
                }
            }
            if raw.ends_with(';') || matches!(word, "&&" | "||" | "|" | "&") {
                break;
            }
        }
    }

    /// `env -u NAME`, `env -uNAME`, `env --unset=NAME`, `env --unset NAME`.
    fn note_env(&mut self, rest: &[String]) {
        let mut words = rest.iter().map(String::as_str);
        while let Some(word) = words.next() {
            let name = match word {
                "-u" | "--unset" => words.next(),
                _ => word
                    .strip_prefix("--unset=")
                    .or_else(|| word.strip_prefix("-u")),
            };
            if let Some(name) = name.filter(|name| is_shell_name(name)) {
                self.emptied.insert(name.to_owned());
            } else if !word.starts_with('-') && !word.contains('=') {
                break;
            }
        }
    }

    /// A `NAME[…]=` element assignment, or a `NAME+=` / self-referencing
    /// `NAME=` inside a loop body.
    fn note_assignment(&mut self, word: &str) {
        let Some((left, value)) = word.split_once('=') else {
            return;
        };
        let (left, append) = match left.strip_suffix('+') {
            Some(left) => (left, true),
            None => (left, false),
        };
        if let Some((name, _)) = left.split_once('[') {
            if is_shell_name(name) {
                self.unread.insert(name.to_owned());
            }
            // #13941: zsh keeps function and alias bodies in these.
            if matches!(name, "functions" | "aliases") {
                self.note_code(value);
            }
            return;
        }
        // A `for` name is set afresh each pass, so its append runs once.
        if !is_shell_name(left) || !self.in_loop || self.loop_names.contains(left) {
            return;
        }
        let own = [format!("${left}"), format!("${{{left}}}")];
        if append || own.iter().any(|own| value.contains(own.as_str())) {
            self.unread.insert(left.to_owned());
        }
    }
}

impl Assigned {
    /// Settle what [`Unmodeled::note`] read, once the command is read.
    ///
    /// What: #13941: reads the handler and alias bodies first. An emptied or
    /// unread name, `PWD` and `OLDPWD` after a directory change, a name with a value that word splitting can split (a blank, a
    /// literal `IFS` character) or that opens an array (`(`), are marked
    /// unreadable. `printf -vNAME` marks its name as input. #13941: after a
    /// sourced file every assigned name is unreadable, and where `command`
    /// holds glob-qualifier code every one is marked so; either way
    /// [`UNSEEN_ENV`] is too, and `command` binds `HOME`.
    /// Test: see the module doc, and
    /// `unseen_code_leaves_the_inherited_environment_unread_13941`.
    pub(super) fn finish_unmodeled(&mut self, command: &str) {
        let mut notes = std::mem::take(&mut self.unmodeled);
        // #13941: a body can span lines, and its quotes decide what expands.
        for body in handler::bodies(&split_heredoc_bodies(command).0) {
            notes.note_code(&body.text);
            notes.sourced |= self.installs_unread_code(&body);
        }
        // #13941: Option 1 fails closed on the raw text (`assigned_qualifier.rs`).
        let qualifier = qualifier::runs_qualifier_code(command);
        if notes.sourced || qualifier {
            let names: Vec<String> = self.kinds.keys().cloned().collect();
            for name in names.iter().map(String::as_str).chain(UNSEEN_ENV) {
                if qualifier {
                    self.mark_qualifier(name);
                } else {
                    self.mark_opaque(name);
                }
            }
            // #13941: a `~` then expands a `HOME` the guard does not read.
            self.home_scopes.push(command.to_owned());
        }
        for name in &notes.input {
            self.mark_input(name);
        }
        let assigned = |this: &Self, name: &str| this.kinds.contains_key(name);
        let mut unread: BTreeSet<String> = notes.unread;
        unread.extend(notes.emptied);
        if notes.dir_changed {
            unread.extend(["PWD", "OLDPWD"].map(str::to_owned));
        }
        let split = self.splitting_chars();
        for (name, values) in self.values.iter().chain(self.sourced.iter()) {
            let splits =
                |value: &String| value.starts_with('(') || value.contains(split.as_slice());
            if name != "IFS" && values.iter().any(splits) {
                unread.insert(name.clone());
            }
        }
        for name in unread {
            if assigned(self, &name) {
                self.mark_opaque(&name);
            }
        }
    }

    /// The characters word splitting splits at: blanks, and every character
    /// of every literal `IFS` value the command assigns. An `IFS` value the
    /// guard does not read adds none: `while IFS=$'\t' read` is common, and
    /// an unread `IFS` is not one of the #13887 forms.
    fn splitting_chars(&self) -> Vec<char> {
        let mut chars = vec![' ', '\t', '\n'];
        for map in [&self.values, &self.sourced] {
            // A value still holding shell syntax (`$'\t'`) is not literal.
            let literal = |value: &&String| !value.contains(['$', '\'', '"', '\\', '`']);
            for value in map.get("IFS").into_iter().flatten().filter(literal) {
                chars.extend(value.chars());
            }
        }
        chars
    }
}

/// #13941: whether `word` ends the command it sits in, so the next word is in
/// command position: a control operator, glued or alone, or an opening `(`
/// or `{`. A redirect operator (`>|`, `>&`, `<(`) is not, but one with a
/// target before the operator is (`2>&1;`).
fn ends_a_command(word: &str) -> bool {
    let kept = word.trim_end_matches([';', '&', '|', '(', '{']);
    COMMAND_STARTERS.contains(&word) || (kept.len() < word.len() && !kept.ends_with(['<', '>']))
}

/// #13941: a redirect word, read by [`redirect`].
struct Redirect {
    /// The operator stands alone (`>`, `2>`, `>|`), so the next word is its
    /// target.
    bare: bool,
    /// A control operator is glued before it (`x;>f`), so it starts a command.
    after_end: bool,
}

/// #13941: `word` as a redirect: a descriptor prefix (`2`, `{fd}`, `&`) or
/// none, then `<` or `>`, with any glued text before the prefix ending a
/// command; `None` for any other word.
fn redirect(word: &str) -> Option<Redirect> {
    let (head, tail) = word.split_at(word.find(['<', '>'])?);
    let head = head.strip_suffix('&').unwrap_or(head);
    let head = match head.rfind('{') {
        Some(brace) if is_redirect_prefix(&head[brace..]) => &head[..brace],
        _ => head.trim_end_matches(|c: char| c.is_ascii_digit()),
    };
    let after_end = !head.is_empty();
    if after_end && !ends_a_command(head) {
        return None;
    }
    let bare = tail == "<<-"
        || tail
            .chars()
            .all(|c| matches!(c, '<' | '>' | '|' | '&' | '!'));
    Some(Redirect { bare, after_end })
}

/// #13941: whether `word` is a redirect, and then whether its target is the
/// next word.
pub(super) fn redirect_alone(word: &str) -> Option<bool> {
    redirect(word).map(|found| found.bare)
}

/// #13941: whether `word` is a control operator standing alone (`;`, `&&`).
fn is_operator_token(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| matches!(c, ';' | '&' | '|'))
}

/// #13941: whether `words[at]` is `source` or `.` in command position.
///
/// Why: `.` is also a common operand (`cp a .`), which sources nothing.
/// What: the word, after any control operator or `)` glued before it and any
/// opening `(` or `{`, is `source` or `.`; and it starts the line, follows a
/// glued operator, a word that [`ends_a_command`], a `case` pattern (`*)`),
/// an assignment prefix, or a [`PRECOMMANDS`] word with option words after
/// it. #13941: redirect words and their targets before the word are skipped
/// first (`>/dev/null . f`, `2> e source f`). Reading too much as a source
/// only marks names.
/// Test: `a_sourced_file_leaves_every_assigned_name_unread_13941`,
/// `a_redirect_before_a_source_word_is_skipped_13941`,
/// `ordinary_trap_alias_and_dot_words_keep_their_verdict_13941`.
fn sources_a_file(words: &[String], at: usize) -> bool {
    runs_in_command_position(words, at, &[".", "source"])
}

/// #13972: whether `words[at]` is one of `names` in command position, read as
/// [`sources_a_file`] reads `.` and `source`; it marks a `trap`, `alias` or
/// `eval` that runs, and not one that is an operand (`grep trap f`).
/// Test: `a_trap_word_as_an_operand_keeps_its_verdict_13972`.
fn runs_in_command_position(words: &[String], at: usize, names: &[&str]) -> bool {
    let raw = words[at].as_str();
    let (glued, tail) = match raw.rfind([';', '&', '|', ')']) {
        Some(cut) => (true, &raw[cut + 1..]),
        None => (false, raw),
    };
    let word = tail.trim_start_matches(['(', '{']);
    if !names.contains(&word) {
        return false;
    }
    glued || word.len() < tail.len() || in_command_position(words, at)
}

/// #13941: whether `words[at]` is in command position, as
/// [`sources_a_file`] describes it.
pub(super) fn in_command_position(words: &[String], at: usize) -> bool {
    // #13941: skip each redirect, and its target when the operator stands
    // alone; one that ends a command leaves the word in command position.
    let mut start = at;
    loop {
        let two_back = start.checked_sub(2).and_then(|k| redirect(&words[k]));
        let (skip, found) = match two_back.filter(|found| found.bare) {
            Some(found) => (2, found),
            None => match start.checked_sub(1).and_then(|k| redirect(&words[k])) {
                Some(found) => (1, found),
                None => break,
            },
        };
        if found.after_end || ends_a_command(&words[start - 1]) {
            return true;
        }
        start -= skip;
    }
    let prefix = |before: &str| {
        before
            .split_once('=')
            .is_some_and(|(name, _)| is_shell_name(name.trim_end_matches('+')))
    };
    let boundary = |before: &str| ends_a_command(before) || before.ends_with(')');
    let options = words[..start]
        .iter()
        .rev()
        // #13941: a lone `-` is the zsh precommand, not an option word.
        .take_while(|w| w.starts_with('-') && w.as_str() != "-")
        .count();
    let precommand = start
        .checked_sub(options + 1)
        .is_some_and(|before| PRECOMMANDS.contains(&bare(&words[before])));
    // #13941: `repeat <n>` puts the next word in command position.
    let repeated = start
        .checked_sub(2)
        .is_some_and(|before| bare(&words[before]) == "repeat");
    let previous = start.checked_sub(1).map(|before| words[before].as_str());
    precommand || repeated || previous.is_none_or(|before| boundary(before) || prefix(before))
}

/// #13972 fix round 2: `words` (the [`super::line_words`] of `line`) with
/// each quoted character read as `\u{1}`, or `None` when `line` does not lex
/// to the same words both ways.
pub(super) fn line_marks(line: &str, words: &[String]) -> Option<Vec<String>> {
    let (lexed, marks) = unseen::words_and_marks(line)?;
    (lexed == words).then_some(marks)
}

// #13972: whether unseen code may move where a relative write lands.
#[path = "unseen_dir.rs"]
mod unseen;
pub(crate) use unseen::{UnseenReads, names_read_past, unseen_order};
pub(super) use unseen::{live_lines, marks_of};
