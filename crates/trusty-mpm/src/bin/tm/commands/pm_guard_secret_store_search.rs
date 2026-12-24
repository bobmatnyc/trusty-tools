//! A search command's arguments, read option by option, for the #13599
//! credential-store tree rule.
//!
//! Why: split from `pm_guard_secret_store_tree.rs` to hold the SLOC cap. A
//! first-non-flag reading took the value of `-g '!*.md'` for the pattern and
//! the pattern for a filter glob, so a store root was ruled out by a "glob"
//! that was really the search pattern.
//! What: [`parse_search`] reads `grep` and its variants, `rg`, `ag`, `ack` and
//! `git grep`; [`filters_rule_out_a_store`] says whether its filters can
//! select no store's file; [`git_grep_no_index`] finds a `git grep
//! --no-index`, which searches files outside any index.
//! Test: `reads_search_option_values_in_every_spelling_13599`,
//! `refuses_every_grep_variant_and_git_grep_no_index_13599`,
//! `custom_types_and_case_insensitive_globs_do_not_lift_13599`.

use super::paths::{CREDENTIAL_STORES, component_matches};
use crate::commands::pm_guard_bash::expand_brace_alternatives;

/// Programs read with `grep`'s option table, searching a tree only under a
/// recursion flag; `rgrep` always recurses (#13599).
const GREP_PROGRAMS: &[&str] = &[
    "grep", "egrep", "fgrep", "ggrep", "gegrep", "gfgrep", "zgrep", "zegrep", "zfgrep", "ugrep",
    "ug", "rgrep",
];

/// The program name [`parse_search`] gives a `git grep --no-index`.
pub(super) const GIT_GREP: &str = "git grep";

/// One search command's arguments, read option by option (#13599).
///
/// What: built by [`parse_search`].
/// Test: `refuses_a_search_rooted_at_or_above_a_store_13599`,
/// `allows_ordinary_work_near_a_store_13599`.
pub(super) struct SearchArgs<'a> {
    /// The search recurses: `rg`/`ag`/`ack`/`rgrep` always, `grep` under a flag.
    pub(super) recursive: bool,
    /// The operands after the pattern; empty means the working directory.
    pub(super) roots: Vec<&'a str>,
    /// `argv` indices that are a pattern or a filter value, never a path.
    pub(super) not_paths: Vec<usize>,
    /// `--include`, `-g`/`--glob`/`--iglob` values.
    globs: Vec<&'a str>,
    /// `-t`/`--type` values.
    types: Vec<&'a str>,
    /// A `--type-add`, `--type-set` or `--type-clear` redefined a type name.
    custom_types: bool,
}

/// The short flags, then the long flags, that take a value, per search program.
///
/// What: only flags whose value is required are listed. A missing entry fails
/// closed: its value reads as the pattern, which leaves the real root a root.
/// An optional-value flag (`ag -C`, `ack -C`, BSD `grep --context`) is left out
/// for that reason.
fn value_flags(program: &str) -> Option<(&'static str, &'static [&'static str])> {
    const GREP: &[&str] = &[
        "regexp",
        "file",
        "max-count",
        "after-context",
        "before-context",
        // #13599: no `context` — BSD grep's `--context[=num]` value is optional.
        "include",
        "exclude",
        "exclude-dir",
        "exclude-from",
        "label",
        "binary-files",
        "group-separator",
        "directories",
        "devices",
    ];
    const RG: &[&str] = &[
        "regexp",
        "file",
        "glob",
        "iglob",
        "type",
        "type-not",
        "type-add",
        "type-clear",
        "max-count",
        "after-context",
        "before-context",
        "context",
        "max-columns",
        "max-depth",
        "maxdepth",
        "encoding",
        "threads",
        "replace",
        "pre",
        "pre-glob",
        "ignore-file",
        "sort",
        "sortr",
        "path-separator",
        "context-separator",
        "field-context-separator",
        "field-match-separator",
        "color",
        "colors",
        "max-filesize",
        "dfa-size-limit",
        "regex-size-limit",
        "engine",
        "hostname-bin",
        "hyperlink-format",
        "generate",
    ];
    const AG: &[&str] = &[
        "max-count",
        "file-search-regex",
        "ignore",
        "ignore-dir",
        "depth",
        "pager",
        "path-to-ignore",
        "workers",
    ];
    const ACK: &[&str] = &[
        "after-context",
        "before-context",
        "max-count",
        "type",
        "ignore-dir",
        "noignore-dir",
        "ignore-file",
        "match",
        "output",
        "pager",
        "type-add",
        "type-set",
        "type-del",
        "range-start",
        "range-end",
    ];
    const GIT: &[&str] = &[
        "regexp",
        "file",
        "after-context",
        "before-context",
        "context",
        "max-count",
        "max-depth",
        "threads",
    ];
    match program {
        p if GREP_PROGRAMS.contains(&p) => Some(("efmABCdD", GREP)),
        "rg" => Some(("efgtTmABCMdEjr", RG)),
        "ag" => Some(("mGgp", AG)),
        "ack" => Some(("ABmg", ACK)),
        GIT_GREP => Some(("efmABC", GIT)),
        _ => None,
    }
}

/// The index of the `grep` word of a `git grep --no-index`, and each `-C`
/// directory git moves to first, when `argv` from `start` is one (#13599).
///
/// What: skips git's global options (`-C`, `-c`, `--git-dir`, `--work-tree`,
/// `--namespace` with their values; any other flag alone); the first other
/// word must be `grep`, and `--no-index` must follow it.
pub(super) fn git_grep_no_index(argv: &[String], start: usize) -> Option<(usize, Vec<&String>)> {
    let mut dirs = Vec::new();
    let mut i = start + 1;
    loop {
        let word = argv.get(i)?.as_str();
        match word {
            "-C" => {
                dirs.push(argv.get(i + 1)?);
                i += 2;
            }
            "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env" => i += 2,
            w if w.starts_with('-') => i += 1,
            "grep" => break,
            _ => return None,
        }
    }
    argv[i + 1..]
        .iter()
        .take_while(|w| *w != "--")
        .any(|w| w == "--no-index")
        .then_some((i, dirs))
}

/// `argv` read as a search command starting at `start`, or `None` for a
/// program [`value_flags`] does not know.
///
/// What: walks the words after the program. A short cluster (`-rn`, `-A3`)
/// ends at its first value-taking letter, whose value is the cluster's rest or
/// the next word; a long flag takes `--name=value` or, when listed in
/// [`value_flags`], the next word. `--` ends the options. With no `-e`, `-f`,
/// `--regexp`, `--file` (or `ag`/`ack` `-g`), the first operand is the pattern
/// and the rest are roots. #13935: grep's recursion options count in any
/// abbreviation ([`spells_long`]).
/// Test: `refuses_a_search_rooted_at_or_above_a_store_13599`,
/// `refuses_an_abbreviated_recursive_flag_13935`.
pub(super) fn parse_search<'a>(
    program: &str,
    argv: &'a [String],
    start: usize,
) -> Option<SearchArgs<'a>> {
    let (short_values, long_values) = value_flags(program)?;
    let grep = GREP_PROGRAMS.contains(&program);
    let mut args = SearchArgs {
        recursive: !grep || program == "rgrep",
        roots: Vec::new(),
        not_paths: Vec::new(),
        globs: Vec::new(),
        types: Vec::new(),
        custom_types: false,
    };
    let mut operands = Vec::new();
    let mut own_pattern = false;
    let mut options_ended = false;
    let mut i = start + 1;
    while let Some(word) = argv.get(i).map(String::as_str) {
        if options_ended || word == "-" || !word.starts_with('-') {
            operands.push(i);
        } else if word == "--" {
            options_ended = true;
        } else {
            let (flag, value) = if let Some(long) = word.strip_prefix("--") {
                match long.split_once('=') {
                    Some((name, v)) => (format!("--{name}"), Some((v, None))),
                    None if long_values.contains(&long) => {
                        i += 1;
                        (word.to_string(), argv.get(i).map(|v| (v.as_str(), Some(i))))
                    }
                    None => (word.to_string(), None),
                }
            } else {
                let cluster = &word[1..];
                args.recursive |= grep
                    && cluster
                        .chars()
                        .take_while(|c| !short_values.contains(*c))
                        .any(|c| c == 'r' || c == 'R');
                match cluster
                    .char_indices()
                    .find(|(_, c)| short_values.contains(*c))
                {
                    Some((at, c)) if at + c.len_utf8() < cluster.len() => {
                        (format!("-{c}"), Some((&cluster[at + c.len_utf8()..], None)))
                    }
                    Some((_, c)) => {
                        i += 1;
                        (format!("-{c}"), argv.get(i).map(|v| (v.as_str(), Some(i))))
                    }
                    None => (word.to_string(), None),
                }
            };
            // #13935: `getopt_long` takes an abbreviation (`--rec`), and
            // `--dir recurse` gives an abbreviation's value as the next word.
            args.recursive |= grep
                && (spells_long(&flag, "--recursive", 4)
                    || spells_long(&flag, "--dereference-recursive", 4)
                    || (value.is_none()
                        && spells_long(&flag, "--directories", 4)
                        && argv.get(i + 1).is_some_and(|v| v == "recurse")));
            // #13599: a redefined type name can select any file name.
            args.custom_types |=
                matches!(flag.as_str(), "--type-add" | "--type-set" | "--type-clear");
            if let Some((value, at)) = value {
                let not_path = match flag.as_str() {
                    "-e" | "--regexp" => {
                        own_pattern = true;
                        true
                    }
                    "-f" | "--file" => {
                        own_pattern = true;
                        false
                    }
                    "-g" if !grep && program != "rg" => {
                        own_pattern = true;
                        true
                    }
                    "-g" | "--glob" | "--iglob" | "--include" => {
                        args.globs.push(value);
                        true
                    }
                    "-t" | "--type" => {
                        args.types.push(value);
                        true
                    }
                    // #13935: `--dir=recurse` is `--directories=recurse`.
                    f if f == "-d" || spells_long(f, "--directories", 4) => {
                        args.recursive |= grep && value == "recurse";
                        false
                    }
                    _ => false,
                };
                if not_path {
                    args.not_paths.extend(at);
                }
            }
        }
        i += 1;
    }
    let mut operands = operands.into_iter();
    if !own_pattern {
        args.not_paths.extend(operands.next());
    }
    args.roots = operands.map(|at| argv[at].as_str()).collect();
    Some(args)
}

/// #13935: whether `flag` spells the long option `full`, in full or as a
/// prefix at least `min` bytes long, as `getopt_long` accepts a unique
/// abbreviation. grep exits without searching on an ambiguous one, so reading
/// it as `full` only adds a refusal.
/// Test: `refuses_an_abbreviated_recursive_flag_13935`.
fn spells_long(flag: &str, full: &str, min: usize) -> bool {
    flag.len() >= min && full.starts_with(flag)
}

/// Whether the search's include filters can select no store's file.
///
/// What: the include globs that are not `!` exclusions; with any present,
/// every one must fail [`glob_can_name_a_store`]. With none, `-t`/`--type`
/// values that are all something other than `toml` rule the stores out,
/// unless a `--type-add`/`--type-set`/`--type-clear` redefined a type (#13599).
pub(super) fn filters_rule_out_a_store(args: &SearchArgs<'_>) -> bool {
    let globs: Vec<&str> = args
        .globs
        .iter()
        .copied()
        .filter(|g| !g.starts_with('!'))
        .collect();
    if !globs.is_empty() {
        return globs.iter().all(|g| !glob_can_name_a_store(g));
    }
    !args.custom_types && !args.types.is_empty() && args.types.iter().all(|t| *t != "toml")
}

/// Whether a search glob can select a store's file by its name.
///
/// What: an exclusion (`!…`) selects everything else, so it can. Otherwise
/// each brace reading's last component is matched against each store's file
/// name, ASCII-case-insensitively, which covers `--iglob` and
/// `--glob-case-insensitive` (#13599); a brace shape the expander cannot read
/// fails closed.
pub(super) fn glob_can_name_a_store(glob: &str) -> bool {
    if glob.starts_with('!') {
        return true;
    }
    let Some(readings) = expand_brace_alternatives(glob) else {
        return true;
    };
    readings.iter().any(|reading| {
        let last = reading.rsplit('/').next().unwrap_or(reading.as_str());
        CREDENTIAL_STORES
            .iter()
            .any(|(_, file)| last == "**" || component_matches(last, file))
    })
}
