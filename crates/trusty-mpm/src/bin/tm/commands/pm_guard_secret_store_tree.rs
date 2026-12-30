//! A search or glob that reaches a credential store through its directory,
//! for the #7266 secret-file read guard (GP-007, #13599).
//!
//! Why: GP-007 refuses a call that NAMES a secret file, so `grep key
//! ~/.trusty-tools/credentials.toml` denies. An agent doing model-route
//! discovery instead searched the directory: `Grep(path = "~/.trusty-tools")`
//! and `grep -rn openrouter ~/.trusty-tools/` name no file, and the store's
//! key line came back in the output. A glob over the directory
//! (`cat ~/.trusty-tools/*.toml`) reached it the same way, because the name
//! rule reads a glob carrying no family's literal core as an ordinary search.
//! What: [`evaluate_credential_store_tree_read`] knows where each credential
//! store sits under the home directory (`paths::CREDENTIAL_STORES`) and
//! refuses: a `Grep` tool call, a recursive `grep` (any variant), `rg`, `ag`,
//! `ack` or `git grep --no-index`, or a `find` with an exec action, whose root
//! is a store's directory or one above it (the home, `/`), as a literal or a
//! glob that can expand onto one; a word reaching a store piped into `xargs`;
//! and any Bash word that is a glob able to expand onto a store's path. A
//! `Grep` glob or type, or a `--include`/`-g`/`-t` filter, that cannot select
//! the store's file name lifts the refusal; so does a listing verb (`ls`,
//! `stat`, `du`, `echo`) taking the glob. A search below the store's directory
//! (`~/.trusty-tools/trusty-mpm/`) is ordinary work and allows. Paths resolve
//! lexically and compare ASCII-case-insensitively: `~`, `~name`, `$HOME` and
//! `${HOME}` from the home, a relative path from the hook's directory as moved
//! by an earlier `cd` segment. A root the guard cannot resolve (a command
//! substitution, any other `$` expansion, a relative path after a `cd` it
//! lost) refuses, as does a command substitution holding a word at or above
//! a store; `|&` is a pipe.
//! Test: `refuses_a_search_rooted_at_or_above_a_store_13599`,
//! `refuses_a_glob_that_can_expand_onto_a_store_13599`,
//! `refuses_find_exec_and_xargs_fed_store_paths_13599`,
//! `allows_ordinary_work_near_a_store_13599`, and end to end in
//! `tests/tm_hook_pm_guard_credential_store_13599.rs`.

use std::path::Path;

use serde_json::Value;

use crate::commands::hook_rewrite::strip_wrapper_prefix;
use crate::commands::pm_guard_bash::{
    split_heredoc_bodies, split_shell_segments, split_shell_segments_raw, tokenize,
};
use crate::commands::pm_guard_secret_read::{
    NESTED_COMMAND_MARKERS, command_basename, pattern_argument_index,
};

// #13599: split out to hold the SLOC cap.
#[path = "pm_guard_secret_store_paths.rs"]
mod paths;
#[path = "pm_guard_secret_store_search.rs"]
mod search;

use paths::{
    Cwd, Reach, UNRESOLVED_VARIABLE, normalize, resolve, root_reach, store_file_matching,
    store_under, word_reach,
};
use search::{
    GIT_GREP, SearchArgs, filters_rule_out_a_store, git_grep_no_index, glob_can_name_a_store,
    parse_search,
};

/// Programs that print a glob's names, never the bytes behind them.
const LISTING_VERBS: &[&str] = &["ls", "stat", "du", "rm", "test", "[", "echo"];

/// Shells whose `-c` string is a command line with pipes of its own.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

/// `find` actions that run a program on each file found.
const FIND_ACTIONS: &[&str] = &["-exec", "-execdir", "-ok", "-okdir"];

/// Classify a tool call that reaches a credential store through a directory:
/// `Some(reason)` denies, `None` allows.
///
/// Why: see the module doc. `evaluate_secret_file_read_gated` asks this after
/// the name rule, on the guarded path and the bypass floor alike, so every
/// caller GP-007 binds, agent or PM, is bound.
/// What: resolves the home with `dirs::home_dir` and defers to
/// [`store_tree_read_at`]; no home means no store to reach, and allows.
/// Test: `tests/tm_hook_pm_guard_credential_store_13599.rs`.
pub(crate) fn evaluate_credential_store_tree_read(
    tool_name: &str,
    tool_input: Option<&Value>,
    cwd: Option<&Path>,
) -> Option<String> {
    let home = dirs::home_dir()?;
    store_tree_read_at(tool_name, tool_input, cwd, &home)
}

/// [`evaluate_credential_store_tree_read`] with the home given (#13599).
///
/// What: `Bash` goes to [`bash_reaches_a_store`], `Grep` to
/// [`grep_tool_reaches_a_store`]; every other tool allows here.
/// Test: `refuses_a_search_rooted_at_or_above_a_store_13599`.
pub(crate) fn store_tree_read_at(
    tool_name: &str,
    tool_input: Option<&Value>,
    cwd: Option<&Path>,
    home: &Path,
) -> Option<String> {
    let home = normalize(home);
    match tool_name {
        "Bash" => bash_reaches_a_store(string_field(tool_input, "command")?, &home, cwd),
        "Grep" => grep_tool_reaches_a_store(tool_input, &home, cwd),
        _ => None,
    }
}

/// A `Grep` tool call whose root is at or above a store, and whose `glob` or
/// `type` does not rule the store's file out.
///
/// What: the root is `path`, or the hook's directory when `path` is absent,
/// which is where the tool searches. A `glob` decides by
/// [`glob_can_name_a_store`]; with no glob, a `type` other than `toml` rules
/// both stores out.
fn grep_tool_reaches_a_store(
    tool_input: Option<&Value>,
    home: &Path,
    cwd: Option<&Path>,
) -> Option<String> {
    let word = string_field(tool_input, "path").unwrap_or(".");
    let store = store_under(&resolve(word, home, cwd)?, home)?;
    let filtered_out = match string_field(tool_input, "glob") {
        Some(glob) => !glob_can_name_a_store(glob),
        None => string_field(tool_input, "type").is_some_and(|t| t != "toml"),
    };
    (!filtered_out).then(|| deny_reason(word, &store, home, "the `Grep` tool"))
}

/// A Bash command whose pipeline feeds a store path to `xargs`, or whose
/// segment searches a tree holding a store or names a glob that can expand
/// onto one.
fn bash_reaches_a_store(command: &str, home: &Path, cwd: Option<&Path>) -> Option<String> {
    // #13599: a here-document body is stdin data, not a command line.
    let (command, _) = split_heredoc_bodies(command);
    let cwd = Cwd::new(cwd);
    pipeline_reason(&command, home, &cwd).or_else(|| segments_reason(&command, home, cwd))
}

/// Each segment of `command` in order, carrying the directory a `cd`,
/// `pushd` or `popd` segment moves to.
///
/// What: walks [`split_shell_segments`]. A segment the lexer cannot read goes
/// to [`unparsable_reason`] (#13599: the #6660 rule binds the PM only).
fn segments_reason(command: &str, home: &Path, mut cwd: Cwd) -> Option<String> {
    for segment in split_shell_segments(command) {
        let argv = match tokenize(&segment) {
            Ok(argv) => argv,
            Err(_) => match unparsable_reason(&segment, home, &cwd) {
                Some(reason) => return Some(reason),
                None => continue,
            },
        };
        let Some(start) = strip_wrapper_prefix(&argv).filter(|i| *i < argv.len()) else {
            continue;
        };
        let program = command_basename(&argv[start]);
        if matches!(program.as_str(), "cd" | "pushd" | "popd") {
            // #13599: a later segment's relative path resolves from here.
            cwd.change(&program, &argv[start + 1..], home);
            continue;
        }
        if let Some(reason) = segment_reason(&segment, &argv, start, &program, home, &cwd) {
            return Some(reason);
        }
    }
    None
}

/// One lexed segment: a shell's `-c` pipeline, a `find` exec, a glob operand,
/// or a recursive search.
fn segment_reason(
    segment: &str,
    argv: &[String],
    start: usize,
    program: &str,
    home: &Path,
    cwd: &Cwd,
) -> Option<String> {
    // #13599: a shell's `-c` string carries pipes the splitter left quoted.
    if let Some(reason) =
        shell_command_string(argv, start, program).and_then(|c| pipeline_reason(c, home, cwd))
    {
        return Some(reason);
    }
    if program == "find"
        && let Some(reason) = find_reason(argv, start, home, cwd)
    {
        return Some(reason);
    }
    let nested = NESTED_COMMAND_MARKERS.iter().any(|m| segment.contains(m));
    // #13599: a search's options are read with their values, so `-g <glob>`
    // is neither its pattern nor its root.
    let (label, search, search_cwd) = search_of(program, argv, start, home, cwd);
    let not_paths: Vec<usize> = match &search {
        Some(_) if nested => Vec::new(),
        Some(args) => args.not_paths.clone(),
        None => pattern_argument_index(segment, argv).into_iter().collect(),
    };
    let operands: Vec<&str> = argv
        .iter()
        .enumerate()
        .skip(start + 1)
        .filter(|(i, _)| !not_paths.contains(i))
        .map(|(_, a)| a.as_str())
        .collect();
    let lists = LISTING_VERBS.contains(&program) && !nested;
    if !lists && let Some(reason) = glob_operand_reason(&operands, home, cwd) {
        return Some(reason);
    }
    // #13599: a command substitution's output (`cat $(find ~/.aws)`) is read
    // as operands; any word inside that reaches a store refuses.
    if nested && let Some(reason) = substituted_store_reason(segment, home, cwd) {
        return Some(reason);
    }
    search_reason(label, &search?, home, &search_cwd)
}

/// The search a segment runs, its label, and the directory it runs in: a
/// `git grep --no-index` after each `-C` (#13599), else the program itself.
fn search_of<'a>(
    program: &'a str,
    argv: &'a [String],
    start: usize,
    home: &Path,
    cwd: &Cwd,
) -> (&'a str, Option<SearchArgs<'a>>, Cwd) {
    let mut search_cwd = cwd.clone();
    if program == "git"
        && let Some((at, dirs)) = git_grep_no_index(argv, start)
    {
        for dir in dirs {
            search_cwd.change("cd", std::slice::from_ref(dir), home);
        }
        return (GIT_GREP, parse_search(GIT_GREP, argv, at), search_cwd);
    }
    (program, parse_search(program, argv, start), search_cwd)
}

/// The command string a `sh -c`/`bash -lc` segment runs.
fn shell_command_string<'a>(argv: &'a [String], start: usize, program: &str) -> Option<&'a str> {
    if !SHELLS.contains(&program) {
        return None;
    }
    let at = argv[start + 1..]
        .iter()
        .position(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains('c'))?;
    argv.get(start + 2 + at).map(String::as_str)
}

/// The first operand that is a glob able to expand onto a store's path.
///
/// What: the word is resolved, then [`store_file_matching`] matches each brace
/// reading of it component by component.
fn glob_operand_reason(operands: &[&str], home: &Path, cwd: &Cwd) -> Option<String> {
    operands.iter().find_map(|word| {
        if !word.contains(['*', '?', '[', '{']) {
            return None;
        }
        match resolve(word, home, cwd.path.as_deref()) {
            Some(path) if !path.to_string_lossy().contains('$') => {
                store_file_matching(&path.to_string_lossy(), home)
                    .map(|store| deny_reason(word, &store, home, "a glob"))
            }
            // #13599: a glob under a `$` the guard cannot resolve; a `${…}`
            // operator or a `$` inside program text is no glob root.
            _ if variable_rooted_glob(word) => Some(reach_reason(
                word,
                &Reach::Unresolved(UNRESOLVED_VARIABLE),
                home,
                "a glob",
            )),
            _ => None,
        }
    })
}

/// The first word inside a segment's command substitution that is at or above
/// a store.
///
/// What: reads only the text of each `$(…)`, `<(…)`, `>(…)` and backtick span
/// that [`substitution_bodies`] finds, so a quoted argument or program text
/// around it is never a root. Only [`Reach::Store`] refuses here; the words
/// are the inner command's, so an unresolved one is not known to be a path.
/// A segment with a substitution after a `cd` to or above a store refuses too.
/// Test: `refuses_a_command_substitution_feeding_a_reader_13599`,
/// `refuses_a_command_substitution_after_a_cd_to_a_store_13599`,
/// `refuses_a_quoted_command_substitution_feeding_a_reader_13599`.
fn substituted_store_reason(segment: &str, home: &Path, cwd: &Cwd) -> Option<String> {
    let how = "a command substitution";
    // #13599: `${VAR}` alone marks a segment nested; it substitutes no command.
    let bodies = substitution_bodies(segment);
    if bodies.is_empty() {
        return None;
    }
    // #13599: `cd ~/.aws && cat $(ls)` reads the directory the `cd` moved to.
    if cwd.moved
        && let Some(store) = cwd.path.as_deref().and_then(|dir| store_under(dir, home))
    {
        return Some(deny_reason(".", &store, home, how));
    }
    bodies
        .iter()
        .flat_map(|body| body.split_whitespace())
        .find_map(|part| {
            // #13599: only the substitution's own words, never an empty one,
            // which would resolve to the working directory.
            let inner = part
                .trim_matches(['\'', '"'])
                .trim_start_matches(['$', '<', '>', '(', '`'])
                .trim_end_matches([')', '`']);
            if inner.is_empty() {
                return None;
            }
            let store = store_under(&resolve(inner, home, cwd.path.as_deref())?, home)?;
            Some(deny_reason(part, &store, home, how))
        })
}

/// The text inside each `$(…)`, `<(…)`, `>(…)` and backtick span of `text`
/// that is not single-quoted (#13599).
///
/// What: a byte scan that tracks single and double quotes and `\` escapes; a
/// paren span ends at its matching `)`, or at the end of `text` when unclosed.
/// Nested spans stay inside their outer span's text.
/// Test: `refuses_a_quoted_command_substitution_feeding_a_reader_13599`,
/// `a_single_quoted_substitution_in_a_quoted_heredoc_body_allows`.
fn substitution_bodies(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let (mut bodies, mut i) = (Vec::new(), 0);
    let (mut single, mut double) = (false, false);
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if !single => i += 1,
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'`' if !single => {
                let end = text[i + 1..].find('`').map_or(text.len(), |n| i + 1 + n);
                bodies.push(&text[i + 1..end]);
                i = end;
            }
            b'$' | b'<' | b'>' if !single && bytes.get(i + 1) == Some(&b'(') => {
                let mut depth = 0usize;
                let end = (i + 1..bytes.len())
                    .find(|&j| {
                        match bytes[j] {
                            b'(' => depth += 1,
                            b')' => depth -= 1,
                            _ => {}
                        }
                        depth == 0
                    })
                    .unwrap_or(text.len());
                bodies.push(&text[i + 2..end]);
                i = end;
            }
            _ => {}
        }
        i += 1;
    }
    bodies
}

/// Whether `word` is a glob rooted at a `$` expansion the guard may not
/// resolve (#13599).
///
/// What: true when a `$` opens the word or a path component (`$D/*`,
/// `~/$D/*`), the word holds no whitespace, and a glob character sits outside
/// every `${…}`. `${OUT_DIR:-build}`, `${HOME##*/}` and awk's `{p+=$4}` are
/// not globs rooted at a variable.
/// Test: `pm_guard_reads_a_parameter_expansion_as_its_operand`,
/// `pm_guard_allows_a_brace_literal_passed_as_an_argument_value`.
fn variable_rooted_glob(word: &str) -> bool {
    if word.contains(char::is_whitespace) || !(word.starts_with('$') || word.contains("/$")) {
        return false;
    }
    let (mut depth, mut prev) = (0usize, '\0');
    let mut glob = false;
    for c in word.chars() {
        match c {
            '{' if prev == '$' || depth > 0 => depth += 1,
            '}' if depth > 0 => depth -= 1,
            '*' | '?' | '[' | '{' if depth == 0 => glob = true,
            _ => {}
        }
        prev = c;
    }
    glob
}

/// A recursive search whose root reaches a store, unless its `--include`,
/// `-g` or `-t` filters rule the store's file out.
///
/// What: the roots are [`SearchArgs::roots`], or the working directory when
/// there are none; each goes to [`root_reach`].
fn search_reason(label: &str, args: &SearchArgs<'_>, home: &Path, cwd: &Cwd) -> Option<String> {
    if !args.recursive || filters_rule_out_a_store(args) {
        return None;
    }
    let how = format!("a recursive `{label}`");
    roots_or_cwd(&args.roots).into_iter().find_map(|word| {
        root_reach(word, home, cwd).map(|reach| reach_reason(word, &reach, home, &how))
    })
}

/// A `find` with an exec action whose start path reaches a store (#13599).
fn find_reason(argv: &[String], start: usize, home: &Path, cwd: &Cwd) -> Option<String> {
    if !argv[start + 1..]
        .iter()
        .any(|w| FIND_ACTIONS.contains(&w.as_str()))
    {
        return None;
    }
    let how = "a `find` with an exec action";
    find_roots(argv, start).into_iter().find_map(|word| {
        root_reach(word, home, cwd).map(|reach| reach_reason(word, &reach, home, how))
    })
}

/// A `find`'s start paths: after its leading options (`-H`, `-L`, `-P`, BSD
/// `-E`/`-X`/`-d`/`-s`/`-x`, `-D` with its value, `-O<n>`, and BSD `-f
/// <path>`), the words before the first expression word. None means `.`.
fn find_roots(argv: &[String], start: usize) -> Vec<&str> {
    let mut roots = Vec::new();
    let mut i = start + 1;
    while let Some(word) = argv.get(i).map(String::as_str) {
        match word {
            "-H" | "-L" | "-P" | "-E" | "-X" | "-d" | "-s" | "-x" => {}
            "-D" => i += 1,
            "-f" => {
                roots.extend(argv.get(i + 1).map(String::as_str));
                i += 1;
            }
            w if w.starts_with("-O") => {}
            _ => break,
        }
        i += 1;
    }
    let rest = argv.get(i..).unwrap_or_default();
    roots.extend(
        rest.iter()
            .map(String::as_str)
            .take_while(|w| !w.starts_with('-') && !matches!(*w, "(" | ")" | "!")),
    );
    roots_or_cwd(&roots)
}

/// `roots`, or the working directory when there are none.
fn roots_or_cwd<'a>(roots: &[&'a str]) -> Vec<&'a str> {
    if roots.is_empty() {
        vec!["."]
    } else {
        roots.to_vec()
    }
}

/// A pipeline in `command` that feeds a word reaching a store into `xargs`,
/// which runs a program on it (#13599).
///
/// What: walks the top-level segments, carrying `cd`. A stage's reaching word
/// is a `find` or search root ([`root_reach`]), or any other non-option word
/// at or above a store ([`store_under`]); a later stage of the same pipeline
/// run by `xargs` refuses. #13935: so does a later stage the lexer cannot
/// read, as it may run `xargs`.
/// Test: `refuses_find_exec_and_xargs_fed_store_paths_13599`,
/// `an_unparsable_stage_after_a_fed_pipe_is_refused_13935`.
fn pipeline_reason(command: &str, home: &Path, cwd: &Cwd) -> Option<String> {
    let raws = split_shell_segments_raw(command);
    let offset = |raw: &str| raw.as_ptr() as usize - command.as_ptr() as usize;
    // #13935: `None` is a stage the lexer cannot read, never an empty argv.
    let words: Vec<Option<Vec<String>>> =
        raws.iter().map(|raw| tokenize(raw.trim()).ok()).collect();
    let mut cwd = cwd.clone();
    let mut fed: Option<(&str, Reach)> = None;
    let mut last_piped = false;
    for (k, argv) in words.iter().enumerate() {
        let piped = k > 0 && {
            let end = offset(raws[k - 1]) + raws[k - 1].len();
            let gap = command.get(end..offset(raws[k])).map(str::trim);
            // #13599: `|&` is cut at `|` then `&`, leaving an empty stage.
            gap == Some("|") || (gap == Some("&") && last_piped && raws[k - 1].trim().is_empty())
        };
        last_piped = piped;
        if !piped {
            fed = None;
        }
        // #13935: an unreadable stage behind a fed pipe may run `xargs`.
        let Some(argv) = argv else {
            if piped && let Some((word, reach)) = &fed {
                let how = "a pipe into a stage this guard cannot parse, which may run `xargs`";
                return Some(reach_reason(word, reach, home, how));
            }
            continue;
        };
        let start = strip_wrapper_prefix(argv).filter(|i| *i < argv.len());
        // `xargs` is its own program word, or a wrapper's.
        let runs_xargs = argv[..start.map_or(argv.len(), |s| s + 1)]
            .iter()
            .any(|w| command_basename(w) == "xargs");
        if piped
            && runs_xargs
            && let Some((word, reach)) = &fed
        {
            return Some(reach_reason(word, reach, home, "a pipe into `xargs`"));
        }
        let Some(start) = start else {
            continue;
        };
        let program = command_basename(&argv[start]);
        if matches!(program.as_str(), "cd" | "pushd" | "popd") {
            cwd.change(&program, &argv[start + 1..], home);
        } else if fed.is_none() {
            fed = stage_reach(&program, argv, start, home, &cwd);
        }
    }
    None
}

/// The first word of one pipeline stage that reaches a store.
fn stage_reach<'a>(
    program: &str,
    argv: &'a [String],
    start: usize,
    home: &Path,
    cwd: &Cwd,
) -> Option<(&'a str, Reach)> {
    let roots = if program == "find" {
        find_roots(argv, start)
    } else if let Some(args) = parse_search(program, argv, start) {
        roots_or_cwd(&args.roots)
    } else {
        return argv[start + 1..]
            .iter()
            .filter(|w| !w.starts_with('-'))
            // #13599: an unresolved `$` word fed to `xargs` refuses too.
            .find_map(|w| Some((w.as_str(), word_reach(w, home, cwd.path.as_deref())?)));
    };
    roots
        .into_iter()
        .find_map(|w| root_reach(w, home, cwd).map(|reach| (w, reach)))
}

/// A segment the lexer cannot read, read on whitespace with quotes dropped:
/// refused when a word reaches a store, as a root or as a glob, or when an
/// earlier `cd` moved to or above a store (#13599).
fn unparsable_reason(segment: &str, home: &Path, cwd: &Cwd) -> Option<String> {
    let how = "a command this guard cannot parse";
    if cwd.moved
        && let Some(store) = cwd.path.as_deref().and_then(|dir| store_under(dir, home))
    {
        return Some(deny_reason(".", &store, home, how));
    }
    segment
        .split_whitespace()
        .map(|w| w.trim_matches(['\'', '"']))
        .find_map(|word| {
            let path = resolve(word, home, cwd.path.as_deref())?;
            let store = store_under(&path, home)
                .or_else(|| store_file_matching(&path.to_string_lossy(), home))?;
            Some(deny_reason(word, &store, home, how))
        })
}

/// A non-empty string field of a tool-input object.
fn string_field<'a>(tool_input: Option<&'a Value>, key: &str) -> Option<&'a str> {
    tool_input
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// The refusal for a root's [`Reach`].
fn reach_reason(word: &str, reach: &Reach, home: &Path, how: &str) -> String {
    match reach {
        Reach::Store(store) => deny_reason(word, store, home, how),
        Reach::Unresolved(why) => format!(
            "`{word}` in {how} is {why}, so this guard cannot rule out a credential store \
             under it (issue #13599): a credential file is never read by searching a directory \
             that holds it. Give the root as a literal path below the store's directory, or \
             one that holds no credential file."
        ),
    }
}

/// The refusal: what reached which store, and the way through. Names the
/// store's home-relative path, never a byte of it.
fn deny_reason(word: &str, store: &Path, home: &Path, how: &str) -> String {
    let store = store.strip_prefix(home).map_or_else(
        |_| store.display().to_string(),
        |rel| format!("~/{}", rel.display()),
    );
    format!(
        "`{word}` in {how} reaches the credential store `{store}` (issue #13599): a credential \
         file is never read, by name, by a glob or by searching a directory that holds it. \
         Search a directory below it that holds no credential file (for example \
         `~/.trusty-tools/trusty-mpm/`), or give a glob that cannot match the store's name." // path-literal: allow
    )
}

#[cfg(test)]
#[path = "pm_guard_secret_store_tree_tests.rs"]
mod tests;
