//! Where each variable a write destination starts with gets its value, and
//! the refusal for a destination the guard cannot resolve (#12322).
//!
//! Why: [`super::Assigned`] resolves a destination through the literal values
//! a command assigns, and a value it cannot read added no reading, so the
//! written word kept its own verdict: `S=$(cmd); echo x > "$S"` was allowed
//! wherever `$S` pointed. Owner ruling A (2026-12-04): refuse a write whose
//! destination the guard cannot resolve to a literal path, except a path taken
//! from `mktemp`.
//! What: [`Assigned::scan`](super::Assigned) records, per name, the kinds of
//! source it saw ([`Kinds`]): a literal value, `mktemp`, a value the guard
//! cannot read (a command substitution, a quote left after lexing), or input
//! (`read`, `mapfile`, `printf -v`, `getopts`, `select`). A `for NAME in
//! <words>` loop assigns each word. [`opaque_dest`] then judges
//! each written destination that starts with an expansion: a command
//! substitution, a `${…}` form other than `${NAME}`, `${NAME:?}` or a
//! `${NAME:-word}` with a literal word (#13033), a special parameter, a
//! name never assigned, a name with an unreadable or input source, a `mktemp`
//! name also assigned another value, and a chain past [`MAX_DEPTH`] are
//! refused. `$HOME` is placed by the trust-anchor rule. #13068: a `~`
//! destination in a shell text that binds `HOME` is refused (`home_binding.rs`),
//! as the guard models no value for it. A `mktemp` call with a template or
//! directory adds that location as a value, so the trust-anchor rule judges
//! where the file lands; a call the guard cannot
//! parse is unreadable. A default-directory `mktemp` lands in `$TMPDIR`; when
//! the command sets `TMPDIR`, its value is `$TMPDIR/<file>`, judged the same
//! way. A `mktemp` the command defines as a function or alias is unreadable.
//! A destination with a literal directory before the expansion keeps the
//! #12419 judgment. #13016: a bare `$NAME` resolves only when its whole name
//! does and every assigned shorter name does; `$C_` is not lifted by `C`.
//! A name whose first assignment appends (`S+=x`) starts with an inherited
//! value and is refused (`assigned_append.rs`).
//! #13020: a second reading records a source only for an assignment in
//! command position, outside quotes and comments (`assigned_words.rs`), and
//! refuses a name the command expands before its first assignment as
//! inherited. Ruling (b): a destination passes only when the base reading
//! resolves it too, so this reading only adds refusals.
//! Test: `pm_guard_assigned_dest_tests.rs`
//! (`an_unreadable_command_substitution_destination_is_refused_12322`,
//! `an_unreadable_parameter_expansion_destination_is_refused_12322`,
//! `an_unreadable_read_destination_is_refused_12322`,
//! `an_unreadable_unassigned_destination_is_refused_12322`,
//! `an_unreadable_deeply_nested_destination_is_refused_12322`,
//! `a_mktemp_destination_stays_allowed_12322`,
//! `a_mktemp_destination_reassigned_or_in_an_anchor_dir_is_refused_12322`,
//! `an_unparseable_mktemp_or_destination_is_refused_12322`,
//! `a_mktemp_function_or_alias_destination_is_refused_12322`,
//! `a_mktemp_in_a_command_set_tmpdir_is_judged_there_12322`,
//! `a_wrapped_or_composite_mktemp_destination_records_its_verdict_12322`,
//! `a_recorded_prefix_does_not_lift_a_longer_name_13016`);
//! `pm_guard_home_rebind_13068_tests.rs`,
//! `pm_guard_differential_13068_tests.rs`.

use super::{AnchorWrite, Assigned, MAX_DEPTH, append, home, is_shell_name, literal_value, words};
use crate::commands::pm_guard_bash::shell_lex::{QuoteScan, has_live_ansi_c_quoting};
use crate::commands::pm_guard_trust_anchor_paths::{braced_param, dequote};
use crate::commands::pm_guard_work_budget::spend;

// #13020 fix round: refusal-only readings beside the lexed sources.
#[path = "assigned_backstop.rs"]
mod backstop;

/// The sources one variable is assigned from anywhere in a command.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Kinds {
    /// A literal value the guard reads.
    literal: bool,
    /// A `mktemp` call the guard parsed.
    mktemp: bool,
    /// A value the guard cannot read.
    opaque: bool,
    /// Input: `read`, `mapfile`, `printf -v`, `getopts`, `select`.
    input: bool,
    /// #13020: expanded before the command first assigns it.
    late: bool,
    /// Its first assignment appends, so it starts with an inherited value.
    pub(super) append_first: bool,
    /// #13941: the command holds text zsh may run as glob-qualifier code.
    qualifier: bool,
}

/// Why a destination cannot be resolved; the text completes "`<token>` …".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unresolved {
    Substitution,
    Expansion,
    Unassigned,
    Opaque,
    Input,
    MixedTemp,
    TooDeep,
    Shadowed,
    /// #13016: unassigned, though a shorter name it starts with is assigned.
    Unbraced,
    /// #13020: expanded before the command assigns it.
    Late,
    /// First assigned with `+=`, so it starts with an inherited value.
    Appended,
    /// #13068: `~` after the command binds `HOME`.
    HomeBound,
    /// #13941: the command holds text zsh may run as glob-qualifier code.
    QualifierCode,
}

impl Kinds {
    /// #13941: whether the guard reads every source of the name.
    pub(super) fn is_read(&self) -> bool {
        !(self.opaque || self.input || self.late || self.append_first || self.qualifier)
    }
}

impl Unresolved {
    /// The clause naming the cause.
    fn why(self) -> &'static str {
        match self {
            Self::Substitution => "is a command substitution",
            Self::Expansion => "is a parameter expansion the guard does not evaluate",
            Self::Unassigned => "is not assigned in this command",
            Self::Opaque => "is assigned a value the guard cannot read (a command substitution)",
            Self::Input => "is set from input (`read`, `mapfile`, `printf -v`, `getopts`)",
            Self::MixedTemp => "is assigned from `mktemp` and also from another value",
            Self::TooDeep => "resolves through more than 4 nested variables",
            Self::Shadowed => {
                "is assigned from `mktemp`, which the command redefines (a function, an alias \
                 or a `PATH` change)"
            }
            Self::HomeBound => {
                "expands `HOME`, which this command binds (an assignment, `read`, `printf -v`, \
                 `unset` or `${HOME:=…}`), so the guard models no value for it"
            }
            Self::Appended => "is first assigned with `+=` in this command",
            Self::QualifierCode => {
                "may be changed by zsh glob-qualifier code: the command holds `(#q`, or a `(` \
                 whose text before the next `)` holds an `e`, `+` or `$` followed by more text \
                 (`*(e:'D=x':)`, `*(+f)`, `*($q)`), or it makes zsh read a value as a pattern (a \
                 `~` flag on an expansion, `GLOB_SUBST`, `emulate`), quoted or not"
            }
            Self::Unbraced => {
                "is not assigned in this command; to end a shorter name before more letters, \
                 brace it (`\"${S}_bak\"`, not `\"$S\"_bak`)"
            }
            Self::Late => {
                "is used before this command assigns it, so it holds an inherited value there"
            }
        }
    }
}

/// Builtins whose name operands are assigned from input.
const INPUT_BUILTINS: [&str; 4] = ["read", "mapfile", "readarray", "select"];

impl Assigned {
    /// The kinds slot for `name`.
    pub(super) fn kind(&mut self, name: &str) -> &mut Kinds {
        self.kinds.entry(name.to_owned()).or_default()
    }

    /// Record a literal source for `name`.
    pub(super) fn mark_literal(&mut self, name: &str) {
        self.kind(name).literal = true;
    }

    /// #13887: record an input source (`printf -vNAME`) for `name`.
    pub(super) fn mark_input(&mut self, name: &str) {
        self.kind(name).input = true;
    }

    /// #13941: record that glob-qualifier code may change `name`.
    pub(super) fn mark_qualifier(&mut self, name: &str) {
        self.kind(name).qualifier = true;
    }

    /// Record a value the guard cannot read for `name`.
    pub(super) fn mark_opaque(&mut self, name: &str) {
        self.kind(name).opaque = true;
    }

    /// Record the names one line's words assign by input or by `for`.
    pub(super) fn add_line_sources(&mut self, words: &[String]) {
        let words: Vec<&str> = words
            .iter()
            .map(|w| w.trim_matches(|c| matches!(c, ';' | '(' | '{')))
            .collect();
        for (at, word) in words.iter().enumerate() {
            let rest = &words[at + 1..];
            if INPUT_BUILTINS.contains(word) {
                let names = rest.iter().take_while(|w| !is_separator(w));
                for name in names.filter(|w| is_shell_name(w)) {
                    self.kind(name).input = true;
                }
            } else if (*word == "printf" && rest.first() == Some(&"-v")) || *word == "getopts" {
                // `printf -v NAME …`; `getopts OPTSTRING NAME`.
                if let Some(name) = rest.get(1).filter(|w| is_shell_name(w)) {
                    self.kind(name).input = true;
                }
            } else if *word == "for" {
                self.add_loop(rest);
            }
        }
    }

    /// `for NAME in <words>`: each word is a value; no `in` reads `"$@"`.
    /// #13033: a positional word ([`is_positional`]) is a value the guard
    /// cannot read, as no `in` is.
    fn add_loop(&mut self, rest: &[&str]) {
        let Some(name) = rest.first().filter(|w| is_shell_name(w)) else {
            return;
        };
        if rest.get(1) != Some(&"in") {
            self.kind(name).opaque = true;
            return;
        }
        for word in rest[2..].iter().take_while(|w| !is_separator(w)) {
            // #13033: `"$@"`, `$*`, `$1` are the caller's arguments, not text.
            match literal_value(word).filter(|value| !is_positional(value)) {
                Some(value) => {
                    self.mark_literal(name);
                    self.push_value(name, value);
                }
                None => {
                    self.kind(name).opaque = true;
                    // #13033: kept for the presence rule's reading.
                    if let Some(value) = literal_value(word) {
                        self.arguments.push(((*name).to_owned(), value));
                    }
                }
            }
        }
    }

    /// Record the source of each assignment `text` makes in command position
    /// ([`words::assignments`], #13020): a `mktemp` the guard parses, a
    /// literal value, or a value it cannot read.
    ///
    /// What: a value that is one `$(…)` or `` `…` ``, optionally inside one
    /// pair of double quotes, with nothing after it, is a `mktemp` source when
    /// [`mktemp_location`] parses the call, and unreadable otherwise. #13020:
    /// a name the text expands before it first assigns it is late: at that
    /// point it holds whatever the environment gave it. Fix round 2: text
    /// whose quotes the scan cannot frame marks the reading unframed, and
    /// [`opaque_dest`] then takes the base verdict alone.
    /// Test: `a_line_start_mktemp_after_a_cd_is_allowed_13016`,
    /// `a_real_command_gets_the_base_verdict_13020`,
    /// `a_decoy_in_a_nested_quote_multiline_string_is_refused_13016`,
    /// `an_assignment_after_the_write_does_not_resolve_it_13020`.
    pub(super) fn add_sources(&mut self, text: &str) {
        // #13016: across lines, only text whose quotes the shared scan frames.
        let framed = !text.contains('\n') || {
            let scan = QuoteScan::new(text);
            scan.balanced && !has_live_ansi_c_quoting(text)
        };
        // #13020 fix round 2: text it cannot frame is left to the base reading.
        self.unframed |= !framed;
        let found = if framed {
            words::assignments(text)
        } else {
            Vec::new()
        };
        self.mark_first_appends(text, &found);
        let used = words::first_references(text, &found);
        let mut seen = std::collections::BTreeSet::new();
        for assignment in &found {
            self.add_source(assignment.name, assignment.value, assignment.append);
            if !seen.insert(assignment.name) {
                continue;
            }
            // #13020: `found` is in text order, so this is the first assignment.
            if used
                .get(assignment.name)
                .is_some_and(|r| *r < assignment.at)
            {
                self.kind(assignment.name).late = true;
            }
        }
        // #13020 fix round: an unreadable value anywhere refuses the name.
        self.mark_raw_unreadable(text);
        // #12322 fix round: a `mktemp` function or alias is not `mktemp`.
        self.mktemp_shadowed |= defines_mktemp(text);
    }

    /// Record the source one assignment of `name` to the raw `value` gives it.
    fn add_source(&mut self, name: &str, value: &str, append: bool) {
        let quoted = value.starts_with('"');
        let inner = value.strip_prefix('"').unwrap_or(value);
        let Some((body, after)) = substitution_body(inner) else {
            match literal_value(value) {
                Some(value) => {
                    self.mark_literal(name);
                    super::push_assigned(&mut self.sourced, name, value, append);
                }
                None => self.kind(name).opaque = true,
            }
            return;
        };
        let after = if quoted {
            after.strip_prefix('"').unwrap_or("x")
        } else {
            after
        };
        match mktemp_location(body).filter(|_| after.is_empty()) {
            Some(location) => {
                self.kind(name).mktemp = true;
                match location {
                    Location::At(path) => self.push_value(name, path),
                    Location::TmpDir(file) => self.in_tmpdir.push((name.to_owned(), file)),
                }
            }
            None => self.kind(name).opaque = true,
        }
    }

    /// Settle the `mktemp` names once the command is read (#12322 fix rounds).
    ///
    /// What: any `PATH` assignment (plain, `export`, `declare`, `env`, `read`,
    /// `printf -v`, or inside a wrapped string) may put another `mktemp`
    /// first, so it ends the exception. Each `$TMPDIR` `mktemp` name gets the
    /// value `$TMPDIR/<file>` when the command sets `TMPDIR`, so the variable
    /// rule and the trust-anchor rule judge where the file lands.
    /// Test: `a_path_change_ends_the_mktemp_exception_12322`,
    /// `a_mktemp_in_a_command_set_tmpdir_is_judged_there_12322`.
    pub(super) fn finish_mktemp(&mut self) {
        // #12322: a changed `PATH` can run another `mktemp`.
        self.mktemp_shadowed |= self.path_set || self.kinds.contains_key("PATH");
        if !self.kinds.contains_key("TMPDIR") {
            return;
        }
        for (name, file) in std::mem::take(&mut self.in_tmpdir) {
            self.push_value(&name, format!("$TMPDIR/{file}"));
        }
    }

    /// Why a destination cannot be resolved, or `None` when both readings
    /// resolve it.
    ///
    /// What: #13020 ruling (b): refused when either reading cannot resolve it.
    /// Fix round 2: text the command-position reading cannot frame is judged
    /// by the base reading alone.
    fn unresolved(&self, word: &str) -> Option<(String, Unresolved)> {
        let base = self.base.as_deref();
        match base {
            Some(base) if self.unframed => base.unresolved_root(word, 0),
            _ => self
                .unresolved_root(word, 0)
                .or_else(|| base.and_then(|base| base.unresolved_root(word, 0))),
        }
    }

    /// Whether `word` starts with a variable whose every value the guard reads,
    /// so that the readings of `word` say where it lands.
    /// Test: `a_resolved_variable_after_a_read_cd_is_judged_by_its_values_followup`.
    pub(crate) fn resolves(&self, word: &str) -> bool {
        let word = dequote(word);
        word.starts_with('$') && self.unresolved(&word).is_none()
    }

    /// Why `word` cannot be resolved, with the token, or `None` when it can
    /// (or does not start with an expansion).
    fn unresolved_root(&self, word: &str, depth: usize) -> Option<(String, Unresolved)> {
        let word = dequote(word);
        // #13068: a value `~` expands a `HOME` the command binds; fail closed.
        if !self.home_scopes.is_empty() && home::is_tilde_home(&word) {
            return Some(("~".to_owned(), Unresolved::HomeBound));
        }
        if word.starts_with("$(") || word.starts_with('`') {
            return Some((word, Unresolved::Substitution));
        }
        if let Some(braced) = word.strip_prefix("${") {
            // #13033: `${S:?}` and `${S:-w}` resolve as `${S}` does; a default
            // that expands is not read.
            if let Some(param) = braced_param(braced) {
                let token = format!("${{{}", &braced[..param.len]);
                if param.default.is_some_and(|w| w.contains(['$', '`'])) {
                    return Some((token, Unresolved::Expansion));
                }
                return self.unresolved_name(param.name, &token, depth);
            }
            let Some(close) = braced.find('}') else {
                return Some((word.clone(), Unresolved::Expansion));
            };
            let token = format!("${{{}}}", &braced[..close]);
            if !is_shell_name(&braced[..close]) {
                return Some((token, Unresolved::Expansion));
            }
            return self.unresolved_name(&braced[..close], &token, depth);
        }
        let after = word.strip_prefix('$')?;
        let run = after
            .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
            .unwrap_or(after.len());
        if run == 0 || after.starts_with(|c: char| c.is_ascii_digit()) {
            let token = word.chars().take(2).collect();
            return Some((token, Unresolved::Unassigned));
        }
        // T8m: the lexer may have dropped the quote that ends the name.
        let known: Vec<&str> = (1..=run)
            .map(|len| &after[..len])
            .filter(|name| self.kinds.contains_key(*name))
            .collect();
        // #13016: the whole name must resolve too; a recorded prefix no longer
        // lifts it. Every prefix is then checked as before.
        let full = &after[..run];
        if let Some((token, why)) = self.unresolved_name(full, &format!("${full}"), depth) {
            let unbraced = why == Unresolved::Unassigned && !known.is_empty();
            return Some((token, if unbraced { Unresolved::Unbraced } else { why }));
        }
        known
            .iter()
            .find_map(|name| self.unresolved_name(name, &format!("${name}"), depth))
    }

    /// Why the variable `name` cannot be resolved, or `None`.
    fn unresolved_name(
        &self,
        name: &str,
        token: &str,
        depth: usize,
    ) -> Option<(String, Unresolved)> {
        let fail = |why| Some((token.to_owned(), why));
        let Some(kinds) = self.kinds.get(name) else {
            return (name != "HOME").then(|| (token.to_owned(), Unresolved::Unassigned));
        };
        if depth >= MAX_DEPTH {
            return fail(Unresolved::TooDeep);
        }
        if let Some(why) = self.unread_source(*kinds) {
            return fail(why);
        }
        self.source_values(name)
            .iter()
            .find_map(|value| self.unresolved_root(value, depth + 1))
    }

    /// Why a name with these sources has a value the guard does not read.
    fn unread_source(&self, kinds: Kinds) -> Option<Unresolved> {
        // #13941: qualifier code may reassign any name, a `mktemp` one too.
        if kinds.qualifier {
            Some(Unresolved::QualifierCode)
        } else if kinds.input {
            Some(Unresolved::Input)
        } else if kinds.late {
            // #13020: before its first assignment the name is inherited.
            Some(Unresolved::Late)
        } else if kinds.append_first {
            Some(Unresolved::Appended)
        } else if kinds.opaque {
            Some(Unresolved::Opaque)
        } else if kinds.mktemp && kinds.literal {
            Some(Unresolved::MixedTemp)
        } else if kinds.mktemp && self.mktemp_shadowed {
            Some(Unresolved::Shadowed)
        } else {
            None
        }
    }

    /// Whether `name` has a value that [`Self::source_values`] leaves out: an
    /// unread source, a `mktemp` in the system temp directory, or none at all.
    /// The placement rule reads an unassigned `HOME` and `PWD`.
    pub(super) fn source_is_unread(&self, name: &str) -> bool {
        match self.kinds.get(name) {
            Some(kinds) => {
                self.unread_source(*kinds).is_some()
                    || self.in_tmpdir.iter().any(|(temp, _)| temp == name)
            }
            None => !matches!(name, "HOME" | "PWD"),
        }
    }

    /// The values the sources of `name` give it. #13020 ruling (b): the base
    /// reading resolves through every value.
    pub(super) fn source_values(&self, name: &str) -> &[String] {
        let map = if self.base_mode {
            &self.values
        } else {
            &self.sourced
        };
        map.get(name).map(Vec::as_slice).unwrap_or_default()
    }
}

/// Whether `value` is a positional parameter: `$@`, `$*`, `$1`..`$9`, or
/// `${N}`, `${@}`, `${*}` (#13033).
/// Test: `a_loop_over_all_arguments_is_an_opaque_value_13033`,
/// `a_loop_over_positional_arguments_is_an_opaque_value_13033`.
fn is_positional(value: &str) -> bool {
    let inner = value
        .strip_prefix("${")
        .and_then(|v| v.strip_suffix('}'))
        .or_else(|| value.strip_prefix('$'));
    inner.is_some_and(|p| {
        matches!(p, "@" | "*") || (!p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    })
}

/// Whether a word ends a builtin's operands or a loop's word list.
fn is_separator(word: &str) -> bool {
    matches!(
        word,
        "" | "do" | "&&" | "||" | "|" | "&" | "<" | ">" | "<<<"
    )
}

/// The body of a `$(…)` or `` `…` `` opening `value`, and the text after it;
/// `None` when it opens neither. An unclosed one runs to the end, with
/// nothing after.
fn substitution_body(value: &str) -> Option<(&str, &str)> {
    if let Some(rest) = value.strip_prefix("$(") {
        let mut depth = 1usize;
        for (i, c) in rest.char_indices() {
            depth = match c {
                '(' => depth + 1,
                ')' => depth - 1,
                _ => depth,
            };
            if depth == 0 {
                spend(i);
                return Some((&rest[..i], &rest[i + 1..]));
            }
        }
        spend(rest.len());
        return Some((rest, "x"));
    }
    let rest = value.strip_prefix('`')?;
    spend(rest.len());
    Some(match rest.find('`') {
        Some(end) => (&rest[..end], &rest[end + 1..]),
        None => (rest, "x"),
    })
}

/// Where a parsed `mktemp` call creates its file.
enum Location {
    /// A path, the template's random part as `*`.
    At(String),
    /// A file name, the random part as `*`, in `$TMPDIR` (the system temp
    /// directory unless the command sets `TMPDIR`).
    TmpDir(String),
}

/// Whether `text` defines a function or alias named `mktemp`: `mktemp()`,
/// `mktemp ()`, `function mktemp`, or `alias … mktemp=` (#12322 fix round).
fn defines_mktemp(text: &str) -> bool {
    let ident = |c: char| c == '_' || c == '-' || c.is_ascii_alphanumeric();
    text.match_indices("mktemp").any(|(at, _)| {
        let before = &text[..at];
        let after = &text[at + "mktemp".len()..];
        if before.chars().next_back().is_some_and(ident)
            || after.chars().next().is_some_and(|c| ident(c) && c != '-')
        {
            return false;
        }
        let line = before.rsplit('\n').next().unwrap_or(before);
        after.trim_start().starts_with('(')
            || before.trim_end().ends_with("function")
            || (after.starts_with('=') && line.contains("alias"))
    })
}

/// Where a `mktemp` call creates its file, or `None` when `body` is not a
/// `mktemp` call the guard parses.
///
/// What: options `-d`, `-u`, `-q` (and combined), `--directory`, `--dry-run`,
/// `--quiet`, `-t`, `--tmpdir[=DIR]`, `-p DIR`, `--suffix[=]S`, and one
/// template. Any other option, a second template, a missing value, a `-t`
/// template holding `/`, or a character outside a plain path word is not
/// parsed. A template with no `-p`/`--tmpdir`/`-t` lands in the cwd.
fn mktemp_location(body: &str) -> Option<Location> {
    let plain = |w: &str| {
        w.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./~+=:%@,-".contains(c))
    };
    let mut words = body.split_whitespace();
    if words.next()? != "mktemp" {
        return None;
    }
    let (mut dir, mut template, mut suffix, mut in_tmp) = (None, None, String::new(), false);
    while let Some(word) = words.next() {
        if !plain(word) {
            return None;
        }
        match word {
            "--directory" | "--dry-run" | "--quiet" => {}
            "-t" | "--tmpdir" => in_tmp = true,
            "-p" => dir = Some(words.next().filter(|w| plain(w))?.to_owned()),
            "--suffix" => suffix = words.next().filter(|w| plain(w))?.to_owned(),
            _ if word.starts_with("--tmpdir=") => dir = Some(word["--tmpdir=".len()..].to_owned()),
            _ if word.starts_with("--suffix=") => suffix = word["--suffix=".len()..].to_owned(),
            _ if word.starts_with("-p") && word.len() > 2 => dir = Some(word[2..].to_owned()),
            _ if word.starts_with('-') => {
                if !word[1..].chars().all(|c| matches!(c, 'd' | 'u' | 'q')) || word.len() == 1 {
                    return None;
                }
            }
            _ if template.is_some() => return None,
            _ => template = Some(word.to_owned()),
        }
    }
    if dir.as_deref() == Some("") {
        return None;
    }
    let random = |t: &str| {
        let kept = t.trim_end_matches('X');
        if t.len() - kept.len() >= 3 {
            format!("{kept}*{suffix}")
        } else {
            format!("{t}{suffix}")
        }
    };
    // The default template is `tmp.` then random letters and digits.
    let default = format!("tmp.*{suffix}");
    Some(match (dir, template) {
        (Some(dir), Some(t)) if !t.contains('/') => {
            Location::At(format!("{}/{}", dir.trim_end_matches('/'), random(&t)))
        }
        (Some(_), Some(_)) => return None,
        (Some(dir), None) => Location::At(format!("{}/{default}", dir.trim_end_matches('/'))),
        (None, Some(t)) if in_tmp && t.contains('/') => return None,
        (None, Some(t)) if in_tmp => Location::TmpDir(random(&t)),
        (None, Some(t)) => Location::At(random(&t)),
        (None, None) => Location::TmpDir(default),
    })
}

/// The path a `NAME=` value that is one `mktemp` substitution creates, its
/// random part as `XXXXXX`; `None` for any other value (#12361).
///
/// Why: the GP-016 here-document grant resolves a destination through the
/// values a command assigns, and `S=$(mktemp -d)` gave it none to read.
/// What: the value is `$(mktemp …)` or `` `mktemp …` ``, optionally inside one
/// pair of double quotes, with nothing after it, and [`mktemp_location`]
/// parses the call. A `$TMPDIR` location joins [`std::env::temp_dir`], which
/// reads the `TMPDIR` the shell's `mktemp` reads; the caller refuses a command
/// that sets `TMPDIR` or `PATH`.
/// Test: `guard_12361_a_quoted_body_never_changes_the_verdict_class`,
/// `guard_12361_an_unparsed_heredoc_or_unresolved_dest_keeps_the_scan`.
pub(crate) fn mktemp_value(value: &str) -> Option<String> {
    let inner = match value.strip_prefix('"') {
        Some(rest) => rest.strip_suffix('"')?,
        None => value,
    };
    let (body, after) = substitution_body(inner)?;
    if !after.is_empty() {
        return None;
    }
    let path = match mktemp_location(body)? {
        Location::At(path) => path,
        Location::TmpDir(file) => std::env::temp_dir().join(file).to_str()?.to_owned(),
    };
    Some(path.replace('*', "XXXXXX"))
}

/// The refusal for a write whose destination starts with a variable or
/// substitution the guard cannot resolve to a literal path, or `None`.
///
/// Why/What: see the module doc. A redirect, `sed -i` or `truncate` target, a
/// copy destination and an `xargs cp -t` directory are judged; a source a
/// link or rename acts on, and a delete operand, are not. A command whose
/// writes cannot be placed is refused (fail closed); the trust-anchor rule
/// refuses it first.
/// Test: `an_unreadable_unassigned_destination_is_refused_12322`,
/// `an_unparseable_mktemp_or_destination_is_refused_12322`.
pub(crate) fn opaque_dest(command: &str) -> Option<String> {
    let writes = match super::super::written_writes(command) {
        Ok(writes) => writes,
        Err(what) => return Some(reason(what, "cannot be placed")),
    };
    let mut assigned: Option<Assigned> = None;
    for write in &writes {
        let word = match write {
            AnchorWrite::File(raw) => dequote(raw),
            AnchorWrite::Into { dest, .. } | AnchorWrite::IntoUnnamed(dest) => dequote(dest),
            _ => continue,
        };
        if !word.starts_with(['$', '`']) {
            continue;
        }
        let assigned = assigned.get_or_insert_with(|| Assigned::of(command));
        if let Some((token, why)) = assigned.unresolved(&word) {
            let what = format!("`{token}` in `{word}`");
            return Some(match why {
                Unresolved::Appended => reason(&what, &append::why(&token)),
                Unresolved::QualifierCode => qualifier_reason(&what),
                why => reason(&what, why.why()),
            });
        }
    }
    // #13068: a `~` destination in a shell text that binds `HOME`.
    if writes.iter().any(home::writes_tilde) {
        let assigned = assigned.get_or_insert_with(|| Assigned::of(command));
        if let Some(word) = home::tilde_dest_in(&assigned.home_scopes) {
            let why = Unresolved::HomeBound.why();
            return Some(reason(&format!("`~` in `{word}`"), why));
        }
    }
    None
}

/// #13941: the refusal for a destination qualifier code may change, with the
/// rephrasings that pass.
fn qualifier_reason(what: &str) -> String {
    format!(
        "Write denied (#13941): the guard cannot rule out that this write's destination names a \
         protected file: {what} {}. To pass, rephrase so no such text is on the command line: \
         put a regex like `(e|es|ed)` in a file and read it with `grep -f FILE`, or in a quoted \
         here-document; run that part as a separate command; or write to the literal absolute \
         path.",
        Unresolved::QualifierCode.why()
    )
}

/// The #12322 refusal text: what the guard could not resolve, and the two
/// forms that pass.
fn reason(what: &str, why: &str) -> String {
    format!(
        "Write denied (#12322): the guard cannot resolve this write's destination to a literal \
         path, so it cannot rule out a protected file: {what} {why}. A form that passes: write to the literal absolute \
         path, or take the path from `mktemp` in the same command (`F=$(mktemp)`, then write to \
         `\"$F\"`)."
    )
}
