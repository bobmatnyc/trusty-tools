//! Where the credential stores sit, how a word resolves to a path, and the
//! glob matcher, for the #13599 credential-store tree rule.
//!
//! Why: split from `pm_guard_secret_store_tree.rs` to hold the SLOC cap. The
//! review found three holes here: a glob root compared as a literal `*`
//! component, a case-sensitive comparison on a case-insensitive volume, and an
//! exponential matcher an agent's run of stars could hang the hook with.
//! What: [`resolve`] reads a word as a path lexically; [`Cwd`] follows `cd`;
//! [`root_reach`] says whether a walked root reaches a store; [`store_under`]
//! and [`store_file_matching`] match a path or glob against the stores'
//! places. Every comparison is ASCII-case-insensitive on every platform: the
//! hook cannot know the volume's case rule, APFS and NTFS fold case by
//! default, and a refused odd-cased spelling costs an agent nothing.
//! [`wildcard_match`] is iterative: O(pattern × text), never exponential.
//! Test: `refuses_a_glob_search_root_or_cd_target_13599`,
//! `refuses_a_store_spelled_in_another_case_13599`,
//! `agent_globs_match_in_polynomial_time_13599`,
//! `refuses_unresolvable_roots_13599`.

use std::path::{Component, Path, PathBuf};

use trusty_common::install_paths::TOOLS_DIR_NAME;

use crate::commands::pm_guard_bash::expand_brace_alternatives;
use crate::commands::pm_guard_work_budget::spend;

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
pub(super) const CREDENTIAL_STORES: &[(&str, &str)] = &[
    (TOOLS_DIR_NAME, "credentials.toml"),
    (".aws", "credentials"),
];

/// The directory a command's segments run in, as `cd` moves it (#13599).
#[derive(Clone, Debug)]
pub(super) struct Cwd {
    /// The resolved directory; `None` when it is not known.
    pub(super) path: Option<PathBuf>,
    /// A `cd` moved to a directory the guard cannot resolve.
    pub(super) lost: bool,
    /// A `cd` in this command moved the directory at all.
    pub(super) moved: bool,
}

impl Cwd {
    /// The hook's own directory, before any `cd`.
    pub(super) fn new(cwd: Option<&Path>) -> Self {
        Self {
            path: cwd.map(normalize),
            lost: false,
            moved: false,
        }
    }

    /// Apply a `cd`, `pushd` or `popd` with its arguments.
    ///
    /// What: the first non-option word is the target, `~` when there is none.
    /// `cd -`, `popd` and a word [`resolve`] cannot read lose the directory.
    pub(super) fn change(&mut self, program: &str, args: &[String], home: &Path) {
        let target = match args.iter().find(|a| *a == "-" || !a.starts_with('-')) {
            _ if program == "popd" => None,
            None => Some("~"),
            Some(a) if a == "-" => None,
            Some(a) => Some(a.as_str()),
        };
        // #13599: a target the guard cannot resolve is not "no directory".
        self.path = target.and_then(|t| resolve(t, home, self.path.as_deref()));
        self.lost = self.path.is_none();
        self.moved = true;
    }
}

/// What a walked root reaches.
pub(super) enum Reach {
    /// The store at or below the root.
    Store(PathBuf),
    /// The root cannot be resolved, so no store can be ruled out; says why.
    Unresolved(&'static str),
}

/// Why [`Reach::Unresolved`] names a `$` expansion [`resolve`] cannot read.
pub(super) const UNRESOLVED_VARIABLE: &str = "a `$` expansion the guard cannot resolve";

/// Whether `word`, as a root a command walks, reaches a store (#13599).
///
/// What: a command substitution (`$(…)`, a backtick) is unresolved; so is a
/// relative word after a `cd` the guard lost. Otherwise the word goes to
/// [`word_reach`].
pub(super) fn root_reach(word: &str, home: &Path, cwd: &Cwd) -> Option<Reach> {
    if word.contains("$(") || word.contains('`') {
        return Some(Reach::Unresolved("a command substitution"));
    }
    if cwd.lost && !word.starts_with(['/', '~', '$']) {
        return Some(Reach::Unresolved(
            "a path relative to a directory an earlier `cd` moved to that the guard cannot resolve",
        ));
    }
    word_reach(word, home, cwd.path.as_deref())
}

/// Whether `word`, resolved, reaches a store; a `$` the guard cannot resolve
/// is [`Reach::Unresolved`].
///
/// What: the resolved word, glob or not, goes to [`store_under`]. A word
/// holding a `$` that [`resolve`] cannot read, or that resolves to a path
/// still holding a `$` component (`$HOME/../$USER`), is unresolved.
/// Test: `refuses_unresolvable_roots_13599`.
pub(super) fn word_reach(word: &str, home: &Path, cwd: Option<&Path>) -> Option<Reach> {
    match resolve(word, home, cwd) {
        Some(path) if !path.to_string_lossy().contains('$') => {
            store_under(&path, home).map(Reach::Store)
        }
        // #13599: `${HOME%/}`, `$PWD`, `$D` expand to a directory the guard
        // cannot name, as `Cwd::change` already treats an unresolved `cd`.
        _ if word.contains('$') => Some(Reach::Unresolved(UNRESOLVED_VARIABLE)),
        _ => None,
    }
}

/// The store at or below `root`, when `root` can be a store's directory or a
/// directory above it.
///
/// What: each brace reading of `root` is matched, as a glob, against every
/// prefix of each store's directory, `/` included. A literal root matches
/// exactly the prefixes it names (#13599: a glob root such as
/// `~/.trusty-*` is the directories it can expand to). #13935: the matching
/// is charged to the work budget first ([`charge_matching`]).
/// Test: `each_rule_whose_work_can_outgrow_its_command_is_charged`.
pub(super) fn store_under(root: &Path, home: &Path) -> Option<PathBuf> {
    let readings = glob_readings(&root.to_string_lossy());
    let patterns: Vec<Vec<String>> = readings.iter().map(|r| components(Path::new(r))).collect();
    // #13935: every prefix of every store's directory is matched.
    let prefixes = CREDENTIAL_STORES.iter().map(|(dir, _)| {
        let place = components(&home.join(dir));
        (0..=place.len()).map(|n| bytes(&place[..n])).sum::<usize>()
    });
    charge_matching(&patterns, prefixes.sum());
    CREDENTIAL_STORES.iter().find_map(|(dir, file)| {
        let place = components(&home.join(dir));
        let reaches = patterns
            .iter()
            .any(|pattern| (0..=place.len()).any(|n| path_glob_matches(pattern, &place[..n])));
        reaches.then(|| home.join(dir).join(file))
    })
}

/// The store whose path the glob path `word` can expand onto. #13935: the
/// matching is charged to the work budget first ([`charge_matching`]).
pub(super) fn store_file_matching(word: &str, home: &Path) -> Option<PathBuf> {
    let patterns: Vec<Vec<String>> = glob_readings(word)
        .iter()
        .map(|r| components(Path::new(r)))
        .collect();
    let stores = CREDENTIAL_STORES
        .iter()
        .map(|(dir, file)| bytes(&components(&home.join(dir).join(file))));
    charge_matching(&patterns, stores.sum());
    CREDENTIAL_STORES
        .iter()
        .map(|(dir, file)| home.join(dir).join(file))
        .find(|store| {
            let store = components(store);
            patterns.iter().any(|p| path_glob_matches(p, &store))
        })
}

/// #13935: charge the brace x glob matching of `patterns` against paths of
/// `path_bytes` bytes in all, ahead of the work.
///
/// Why: a word's brace readings multiply ([`glob_readings`]), and each is
/// matched against every store path, so the work outgrows the command.
/// What: the matcher is O(pattern x text) per comparison, so a glob reading
/// is charged its bytes times the paths' bytes; a literal reading, compared
/// in one pass, its bytes plus the paths' bytes, which keeps a long ordinary
/// command within the budget.
/// Test: `each_rule_whose_work_can_outgrow_its_command_is_charged`.
fn charge_matching(patterns: &[Vec<String>], path_bytes: usize) {
    let units = patterns.iter().fold(0usize, |units, pattern| {
        let glob = pattern.iter().any(|c| c.contains(['*', '?', '[']));
        let cost = if glob {
            bytes(pattern).saturating_mul(path_bytes)
        } else {
            bytes(pattern).saturating_add(path_bytes)
        };
        units.saturating_add(cost)
    });
    spend(units);
}

/// The bytes of a path's components, one more for each separator.
fn bytes(components: &[String]) -> usize {
    components.iter().map(|c| c.len() + 1).sum()
}

/// Each brace reading of `word`; a shape the expander cannot read has its
/// outermost group widened to `*`, failing toward a match.
fn glob_readings(word: &str) -> Vec<String> {
    expand_brace_alternatives(word).unwrap_or_else(|| vec![widen_braces(word)])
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

/// `word` as an absolute, lexically normalized path.
///
/// What: `~`, `$HOME` and `${HOME}` (alone or before `/`) resolve from `home`;
/// `~+` from `cwd`; `~name` from `home`'s parent, where a user's home sits
/// beside the operator's (#13599); an absolute word stands; any other `~…` or
/// `$…` word is unknown and yields `None`; a relative word joins `cwd`, and
/// yields `None` without one.
pub(super) fn resolve(word: &str, home: &Path, cwd: Option<&Path>) -> Option<PathBuf> {
    let from_home = ["~", "$HOME", "${HOME}"].iter().find_map(|prefix| {
        let rest = word.strip_prefix(prefix)?;
        (rest.is_empty() || rest.starts_with('/')).then(|| rest.trim_start_matches('/'))
    });
    let joined = match from_home {
        Some(rest) => home.join(rest),
        None if word.starts_with('/') => PathBuf::from(word),
        None if word.starts_with('~') => {
            let (name, rest) = word[1..].split_once('/').unwrap_or((&word[1..], ""));
            match name {
                "+" => cwd?.join(rest),
                "-" | "" => return None,
                name if name.contains(['$', '`', '(']) => return None,
                name => home.parent()?.join(name).join(rest),
            }
        }
        None if word.starts_with('$') => return None,
        None => cwd?.join(word),
    };
    Some(normalize(&joined))
}

/// `path` with `.` dropped and `..` applied, without touching the filesystem.
pub(super) fn normalize(path: &Path) -> PathBuf {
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
    wildcard_match(
        pattern,
        path,
        |p| p == "**",
        |p, name| component_matches(p, name),
    )
}

/// Whether one glob component can match `name`, failing toward a match.
///
/// What: `?` and a bracket class each widen to `*`, which reads more names
/// than the shell would, never fewer; then [`wildcard_match`] decides, with
/// letters compared ASCII-case-insensitively.
pub(super) fn component_matches(glob: &str, name: &str) -> bool {
    let mut widened = Vec::with_capacity(glob.len());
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
    let name: Vec<char> = name.chars().collect();
    wildcard_match(
        &widened,
        &name,
        |c| *c == '*',
        |p, n| p.eq_ignore_ascii_case(n),
    )
}

/// Whether `pattern` matches all of `text`, where an element `is_star` says
/// is a star matches any run of elements and any other matches one element
/// `matches` accepts.
///
/// Why: #13599 review — the recursive matcher backtracked once per star, so a
/// word of forty stars hung the hook. An agent writes these globs.
/// What: the iterative two-pointer match. On a mismatch it resumes from the
/// last star, one text element further on; no earlier star is ever revisited,
/// so the work is O(pattern × text).
/// Test: `agent_globs_match_in_polynomial_time_13599`.
fn wildcard_match<P, T>(
    pattern: &[P],
    text: &[T],
    is_star: impl Fn(&P) -> bool,
    matches: impl Fn(&P, &T) -> bool,
) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut resume: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(star) if is_star(star) => {
                resume = Some((p + 1, t));
                p += 1;
            }
            Some(element) if matches(element, &text[t]) => {
                p += 1;
                t += 1;
            }
            _ => match resume {
                Some((after_star, from)) => {
                    resume = Some((after_star, from + 1));
                    p = after_star;
                    t = from + 1;
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(is_star)
}
