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
//! store sits under the home directory ([`CREDENTIAL_STORES`]) and refuses:
//! a `Grep` tool call, or a recursive `grep`/`rg`/`ag`/`ack`, whose search root
//! is a store's directory or one above it (the home, `/`); and any Bash word
//! that is a glob able to expand onto a store's path. A `Grep` glob or type, or
//! a `--include`/`-g`/`-t` filter, that cannot select the store's file name
//! lifts the refusal; so does a listing verb (`ls`, `stat`, `du`, `echo`)
//! taking the glob. A search below the store's directory
//! (`~/.trusty-tools/trusty-mpm/`) is ordinary work and allows. Paths resolve
//! lexically: `~`, `$HOME` and `${HOME}` from the home, a relative path from
//! the hook's directory as moved by an earlier `cd` segment.
//! Test: `refuses_a_search_rooted_at_or_above_a_store_13599`,
//! `refuses_a_glob_that_can_expand_onto_a_store_13599`,
//! `allows_ordinary_work_near_a_store_13599`, and end to end in
//! `tests/tm_hook_pm_guard_credential_store_13599.rs`.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use trusty_common::install_paths::TOOLS_DIR_NAME;
use trusty_mpm::daemon::managed_routes::inproject::untracked_sync::glob_match;

use crate::commands::hook_rewrite::strip_wrapper_prefix;
use crate::commands::pm_guard_bash::{expand_brace_alternatives, split_shell_segments, tokenize};
use crate::commands::pm_guard_secret_read::{
    NESTED_COMMAND_MARKERS, command_basename, pattern_argument_index,
};

/// Each credential store a fixed home-relative directory holds: the directory
/// and the store's file name.
///
/// Why: a directory search reaches a store only through where it sits, so the
/// rule needs the place, not only the name `pm_guard_bash::secret_file_copy`'s
/// name class already carries. `~/.trusty-tools/credentials.toml` is the
/// `trusty-common` file key store (#2401); `~/.aws/credentials` is the AWS
/// CLI's. A file at the home's top level (`~/.netrc`) is covered by the home
/// itself being a search root above every entry here.
/// Test: `refuses_a_search_rooted_at_or_above_a_store_13599`.
const CREDENTIAL_STORES: &[(&str, &str)] = &[
    (TOOLS_DIR_NAME, "credentials.toml"),
    (".aws", "credentials"),
];

/// Programs that search a directory tree with no recursion flag.
const TREE_SEARCH_PROGRAMS: &[&str] = &["rg", "ag", "ack"];

/// Programs that search a tree only under a recursion flag.
const GREP_PROGRAMS: &[&str] = &["grep", "egrep", "fgrep"];

/// Programs that print a glob's names, never the bytes behind them.
const LISTING_VERBS: &[&str] = &["ls", "stat", "du", "rm", "test", "[", "echo"];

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

/// A Bash command whose segment searches a tree holding a store, or names a
/// glob that can expand onto one.
///
/// What: walks [`split_shell_segments`] in order, carrying the working
/// directory a `cd` or `pushd` segment moves to. A segment the lexer cannot
/// read is skipped: the guard's #6660 rule has already refused it.
fn bash_reaches_a_store(command: &str, home: &Path, cwd: Option<&Path>) -> Option<String> {
    let mut cwd = cwd.map(Path::to_path_buf);
    for segment in split_shell_segments(command) {
        let Ok(argv) = tokenize(&segment) else {
            continue;
        };
        let Some((start, word)) = strip_wrapper_prefix(&argv).and_then(|i| Some((i, argv.get(i)?)))
        else {
            continue;
        };
        let program = command_basename(word);
        if program == "cd" || program == "pushd" {
            // #13599: a later segment's relative path resolves from here.
            let dir = argv[start + 1..]
                .iter()
                .find(|a| !a.starts_with('-'))
                .map_or("~", String::as_str);
            cwd = resolve(dir, home, cwd.as_deref());
            continue;
        }
        let pattern = pattern_argument_index(&segment, &argv);
        let operands: Vec<&str> = argv
            .iter()
            .enumerate()
            .skip(start + 1)
            .filter(|(i, _)| Some(*i) != pattern)
            .map(|(_, a)| a.as_str())
            .collect();
        let lists = LISTING_VERBS.contains(&program.as_str())
            && !NESTED_COMMAND_MARKERS.iter().any(|m| segment.contains(m));
        if !lists && let Some(reason) = glob_operand_reason(&operands, home, cwd.as_deref()) {
            return Some(reason);
        }
        if let Some(reason) = search_reason(&program, &operands, home, cwd.as_deref()) {
            return Some(reason);
        }
    }
    None
}

/// The first operand that is a glob able to expand onto a store's path.
///
/// What: the word is resolved, then each brace reading of it is matched
/// component by component; a brace shape the expander cannot read has its
/// outermost group widened to `*`, failing toward a match.
fn glob_operand_reason(operands: &[&str], home: &Path, cwd: Option<&Path>) -> Option<String> {
    operands.iter().find_map(|word| {
        if !word.contains(['*', '?', '[', '{']) {
            return None;
        }
        let path = resolve(word, home, cwd)?.to_string_lossy().into_owned();
        let readings =
            expand_brace_alternatives(&path).unwrap_or_else(|| vec![widen_braces(&path)]);
        let reaches = |store: &PathBuf| {
            readings.iter().any(|reading| {
                path_glob_matches(&components(Path::new(reading)), &components(store))
            })
        };
        CREDENTIAL_STORES
            .iter()
            .map(|(dir, file)| home.join(dir).join(file))
            .find(reaches)
            .map(|store| deny_reason(word, &store, home, "a glob"))
    })
}

/// `word` with the span from its first `{` to its last `}` replaced by `*`.
fn widen_braces(word: &str) -> String {
    match (word.find('{'), word.rfind('}')) {
        (Some(open), Some(close)) if open < close => {
            format!("{}*{}", &word[..open], &word[close + 1..])
        }
        _ => word.to_string(),
    }
}

/// A recursive search whose root is at or above a store, unless its
/// `--include`, `-g` or `-t` filters rule the store's file out.
///
/// What: the roots are the operands that are not flags, or the working
/// directory when there are none. A flag's value is read as a root too; it
/// resolves below the working directory, so it can refuse only when that
/// directory is itself at or above a store.
fn search_reason(
    program: &str,
    operands: &[&str],
    home: &Path,
    cwd: Option<&Path>,
) -> Option<String> {
    let recursive = TREE_SEARCH_PROGRAMS.contains(&program)
        || (GREP_PROGRAMS.contains(&program) && operands.iter().any(|a| recursion_flag(a)));
    if !recursive || filters_rule_out_a_store(operands) {
        return None;
    }
    let mut roots: Vec<&str> = operands
        .iter()
        .copied()
        .filter(|a| !a.starts_with('-'))
        .collect();
    if roots.is_empty() {
        roots.push(".");
    }
    roots.into_iter().find_map(|word| {
        let store = store_under(&resolve(word, home, cwd)?, home)?;
        let how = format!("a recursive `{program}`");
        Some(deny_reason(word, &store, home, &how))
    })
}

/// Whether `arg` turns on `grep`'s directory recursion.
fn recursion_flag(arg: &str) -> bool {
    match arg.strip_prefix("--") {
        Some(long) => {
            matches!(
                long,
                "recursive" | "dereference-recursive" | "directories=recurse"
            )
        }
        None => arg.starts_with('-') && arg[1..].contains(['r', 'R']),
    }
}

/// Whether the search's include filters can select no store's file.
///
/// What: the `--include=`/`--include`, `-g`/`--glob`/`--iglob` values that are
/// not `!` exclusions; with any present, every one must fail
/// [`glob_can_name_a_store`]. With none, `-t`/`--type` values that are all
/// something other than `toml` rule the stores out.
fn filters_rule_out_a_store(args: &[&str]) -> bool {
    let mut globs = Vec::new();
    let mut types = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        let next = args.get(i + 1).copied();
        match *arg {
            "--include" | "-g" | "--glob" | "--iglob" => globs.extend(next),
            "-t" | "--type" => types.extend(next),
            _ => {
                if let Some(v) = ["--include=", "--glob=", "--iglob="]
                    .iter()
                    .find_map(|p| arg.strip_prefix(p))
                {
                    globs.push(v);
                } else if let Some(v) = arg.strip_prefix("--type=") {
                    types.push(v);
                }
            }
        }
    }
    globs.retain(|g| !g.starts_with('!'));
    if !globs.is_empty() {
        return globs.iter().all(|g| !glob_can_name_a_store(g));
    }
    !types.is_empty() && types.iter().all(|t| *t != "toml")
}

/// Whether a search glob can select a store's file by its name.
///
/// What: an exclusion (`!…`) selects everything else, so it can. Otherwise
/// each brace reading's last component is matched against each store's file
/// name; a brace shape the expander cannot read fails closed.
fn glob_can_name_a_store(glob: &str) -> bool {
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

/// The store at or below `root`, when `root` is a store's directory or above it.
fn store_under(root: &Path, home: &Path) -> Option<PathBuf> {
    CREDENTIAL_STORES
        .iter()
        .find(|(dir, _)| home.join(dir).starts_with(root))
        .map(|(dir, file)| home.join(dir).join(file))
}

/// `word` as an absolute, lexically normalized path.
///
/// What: `~`, `$HOME` and `${HOME}` (alone or before `/`) resolve from `home`;
/// an absolute word stands; any other `~…` or `$…` word is unknown and yields
/// `None`; a relative word joins `cwd`, and yields `None` without one.
fn resolve(word: &str, home: &Path, cwd: Option<&Path>) -> Option<PathBuf> {
    let from_home = ["~", "$HOME", "${HOME}"].iter().find_map(|prefix| {
        let rest = word.strip_prefix(prefix)?;
        (rest.is_empty() || rest.starts_with('/')).then(|| rest.trim_start_matches('/'))
    });
    let joined = match from_home {
        Some(rest) => home.join(rest),
        None if word.starts_with('/') => PathBuf::from(word),
        None if word.starts_with(['~', '$']) => return None,
        None => cwd?.join(word),
    };
    Some(normalize(&joined))
}

/// `path` with `.` dropped and `..` applied, without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The normal components of an absolute path, as strings.
fn components(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// Whether the glob components `pattern` can match the path components `path`.
///
/// What: a `**` component matches any number of components; any other matches
/// exactly one through [`component_matches`].
fn path_glob_matches(pattern: &[String], path: &[String]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first == "**" => {
            (0..=path.len()).any(|skip| path_glob_matches(rest, &path[skip..]))
        }
        Some((first, rest)) => path.split_first().is_some_and(|(name, tail)| {
            component_matches(first, name) && path_glob_matches(rest, tail)
        }),
    }
}

/// Whether one glob component can match `name`, failing toward a match.
///
/// What: `?` and a bracket class each widen to `*`, which reads more names
/// than the shell would, never fewer; then the shared `*` matcher decides.
fn component_matches(glob: &str, name: &str) -> bool {
    let mut widened = String::with_capacity(glob.len());
    let mut chars = glob.chars();
    while let Some(c) = chars.next() {
        match c {
            '?' => widened.push('*'),
            '[' => {
                widened.push('*');
                for skipped in chars.by_ref() {
                    if skipped == ']' {
                        break;
                    }
                }
            }
            other => widened.push(other),
        }
    }
    glob_match(&widened, name)
}

/// A non-empty string field of a tool-input object.
fn string_field<'a>(tool_input: Option<&'a Value>, key: &str) -> Option<&'a str> {
    tool_input
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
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
         `~/.trusty-tools/trusty-mpm/`), or give a glob that cannot match the store's name."
    )
}

#[cfg(test)]
#[path = "pm_guard_secret_store_tree_tests.rs"]
mod tests;
