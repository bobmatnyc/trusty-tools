//! Shell forms that change a variable's value, or how its expansion splits,
//! in ways the assignment readers do not follow (#13887).
//!
//! Why: [`Assigned`] resolves a destination through the literal values a
//! command assigns. A `cd` resets `PWD`; `unset`, `local` and `env -u` empty a
//! name; arrays, element assignments and name references hold values the
//! reader does not model; a value with a blank or an `IFS` character splits
//! into several words; an append in a loop, a zsh `repeat` or a function
//! body runs more than once; `printf
//! -vNAME` assigns from input. A write through such a name was judged by a
//! value the shell does not use.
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
//! `an_append_in_a_function_or_zsh_repeat_is_unread_13887`);
//! `pm_guard_assigned_dest_tests.rs`
//! (`an_array_split_or_removed_destination_is_refused_13887`).

use std::collections::BTreeSet;

use super::{Assigned, is_shell_name};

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
}

/// The builtins that declare or empty the names after them.
const DECLARERS: [&str; 4] = ["local", "declare", "typeset", "unset"];

/// `word` without the `;`, parentheses and braces a blank split leaves on it.
fn bare(word: &str) -> &str {
    word.trim_matches(|c| matches!(c, ';' | '(' | ')' | '{' | '}'))
}

impl Unmodeled {
    /// Read one line's `words`.
    pub(super) fn note(&mut self, words: &[String]) {
        for (at, raw) in words.iter().enumerate() {
            let word = bare(raw);
            let rest = &words[at + 1..];
            // #13887: a function body runs once per call, with no `do`.
            if raw.contains("()")
                || (raw == "(" && rest.first().is_some_and(|w| w.starts_with(')')))
            {
                self.in_loop = true;
            }
            match word {
                "cd" | "pushd" | "popd" => self.dir_changed = true,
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
    /// What: an emptied or unread name, `PWD` and `OLDPWD` after a directory
    /// change, a name with a value that word splitting can split (a blank, a
    /// literal `IFS` character) or that opens an array (`(`), are marked
    /// unreadable. `printf -vNAME` marks its name as input.
    /// Test: see the module doc.
    pub(super) fn finish_unmodeled(&mut self) {
        let notes = std::mem::take(&mut self.unmodeled);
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
