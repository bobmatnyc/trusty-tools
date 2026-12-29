//! What changed between baseline and candidate, and the trees themselves.
//!
//! What: [`judge_paths`] refuses a candidate that does not descend from the
//! baseline, a changed path no surface names, a changed `.gitattributes`
//! (check 3), and returns the changed locked and exempt paths;
//! [`refuse_locked`] is check 4. [`tree_files`] returns the raw files of one commit. Renames are not followed: both paths are judged.
//! Test: this file's unit tests and `tests/rule_gate_check.rs`.

use std::collections::{BTreeMap, BTreeSet};

use globset::{GlobBuilder, GlobMatcher};
use unicode_normalization::UnicodeNormalization as _;

use super::error::{GateError, is_hidden, refuse, refuse_all, tool};
use super::git::Repo;
use super::policy::{Mode, Surface};

/// The compiled surfaces of a ruleset.
#[derive(Debug)]
pub struct Surfaces(Vec<Compiled>);

#[derive(Debug)]
struct Compiled {
    text: String,
    glob: GlobMatcher,
    /// Of a locked surface: the same glob, for a [`folded`] path.
    spelling: Option<GlobMatcher>,
    mode: Mode,
}

fn matcher(glob: &str) -> Result<GlobMatcher, globset::Error> {
    let glob = GlobBuilder::new(glob).literal_separator(true).build()?;
    Ok(glob.compile_matcher())
}

/// `glob` for folded paths, or `None` when folding could change its meaning.
///
/// What: a class, an escape and `?` stand for single characters, and folding
/// changes their number or range. No other character may fold to glob syntax.
/// Test: `a_locked_glob_that_cannot_be_folded_is_refused`.
fn folded_glob(glob: &str) -> Option<String> {
    let syntax = |text: &str| text.chars().filter(|c| "*?[]{},\\".contains(*c)).count();
    let key = folded(glob);
    let safe = !glob.contains(['?', '[', ']', '\\']) && syntax(glob) == syntax(&key);
    safe.then_some(key)
}

impl Surfaces {
    /// Compile the globs; `*` does not cross a `/`, `**` does. A locked glob
    /// that cannot be compared with other spellings is refused.
    pub fn compile(surfaces: &[Surface]) -> Result<Self, GateError> {
        surfaces
            .iter()
            .map(|s| {
                let bad = |e: globset::Error| refuse(1, format!("surface {:?}: {e}", s.glob));
                let glob = matcher(&s.glob).map_err(bad)?;
                let spelling = if s.mode == Mode::Locked {
                    let key = folded_glob(&s.glob).ok_or_else(|| {
                        refuse(
                            1,
                            format!(
                                "surface {:?}: a locked glob cannot have ?, [, ], \\ or a \
                                 look-alike of glob syntax; use plain names, * and **",
                                s.glob
                            ),
                        )
                    })?;
                    Some(matcher(&key).map_err(bad)?)
                } else {
                    None
                };
                Ok(Compiled {
                    text: s.glob.clone(),
                    glob,
                    spelling,
                    mode: s.mode,
                })
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// The strictest mode that names `path`, or `None`.
    ///
    /// Test: `the_strictest_surface_wins`.
    pub(super) fn mode(&self, path: &str) -> Option<Mode> {
        self.0
            .iter()
            .filter(|s| s.glob.is_match(path))
            .map(|s| s.mode)
            .max()
    }

    /// The locked surface whose glob, folded, names the folded path `key`.
    fn locked_spelling(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|s| s.spelling.as_ref().is_some_and(|glob| glob.is_match(key)))
            .map(|s| s.text.as_str())
    }

    /// Whether a surface is exactly `path`, not a pattern that covers it.
    fn names(&self, path: &str) -> bool {
        self.0.iter().any(|s| s.text == path)
    }
}

/// One file of a commit.
#[derive(Debug)]
pub struct TreeFile {
    pub path: String,
    /// The git file mode, `100644` or `100755`.
    pub mode: String,
    pub exempt: bool,
    pub bytes: Vec<u8>,
}

/// Whether `path` is a git attributes file, in any spelling a file system
/// that ignores case would read.
fn is_attributes(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(".gitattributes"))
}

/// Whether a git file mode is a plain file; symlinks and submodules are not.
fn is_plain(mode: &str) -> bool {
    matches!(mode, "100644" | "100755" | "100664")
}

/// A path the gate can judge and write: UTF-8 with only plain components.
fn plain_path(raw: &[u8]) -> Result<&str, GateError> {
    let plain = |c: &str| !matches!(c, "" | "." | "..") && !c.eq_ignore_ascii_case(".git");
    match std::str::from_utf8(raw) {
        Ok(path) if path.split('/').all(plain) => Ok(path),
        _ => Err(refuse(
            3,
            format!("{:?} is not a plain path", String::from_utf8_lossy(raw)),
        )),
    }
}

/// One entry of `git diff-tree --raw -z`.
#[derive(Debug, PartialEq, Eq)]
struct Change<'a> {
    path: &'a [u8],
    before: &'a str,
    after: &'a str,
}

/// Test: `a_raw_diff_is_split_into_changes`.
fn parse_changes(out: &[u8]) -> Result<Vec<Change<'_>>, GateError> {
    let bad = || tool("git diff-tree printed an unknown format");
    let mut fields = out.split(|b| *b == 0);
    let mut changes = Vec::new();
    while let Some(head) = fields.next() {
        if head.is_empty() {
            break;
        }
        let head = std::str::from_utf8(head).map_err(|_| bad())?;
        let mut words = head.strip_prefix(':').ok_or_else(bad)?.split(' ');
        let (Some(before), Some(after)) = (words.next(), words.next()) else {
            return Err(bad());
        };
        let path = fields.next().filter(|p| !p.is_empty()).ok_or_else(bad)?;
        changes.push(Change {
            path,
            before,
            after,
        });
    }
    Ok(changes)
}

/// The changed paths a surface names, by how they are judged.
#[derive(Debug, Default)]
pub struct ChangedPaths {
    pub locked: Vec<String>,
    pub exempt: Vec<String>,
}

/// Check 4 of a project without exact approvals: no locked path may change.
pub fn refuse_locked(locked: &[String]) -> Result<(), GateError> {
    if locked.is_empty() {
        return Ok(());
    }
    let findings = locked.iter().map(|p| format!("locked path {p} changed"));
    Err(refuse_all(4, findings.collect()))
}

/// Check 3 over every path that differs between the two commits; returns the
/// changed locked and exempt paths.
///
/// What: a `.gitattributes` file changes what a checkout or an archive holds,
/// which the gate does not see, so it needs a surface of its own.
/// Test: `a_changed_attributes_file_needs_its_own_surface`.
pub fn judge_paths(
    repo: &Repo,
    surfaces: &Surfaces,
    baseline: &str,
    candidate: &str,
) -> Result<ChangedPaths, GateError> {
    if !repo.is_ancestor(baseline, candidate)? {
        return Err(refuse(
            3,
            "the candidate does not descend from the baseline",
        ));
    }
    let args = [
        "diff-tree",
        "-r",
        "-z",
        "--raw",
        "--no-renames",
        "--ignore-submodules=none",
        baseline,
        candidate,
    ];
    let out = repo.read(&args, None)?;
    let (mut unknown, mut changed) = (Vec::new(), ChangedPaths::default());
    for change in parse_changes(&out)? {
        let path = plain_path(change.path)?;
        // 000000 is the absent side of an added or deleted file.
        if [change.before, change.after]
            .iter()
            .any(|mode| *mode != "000000" && !is_plain(mode))
        {
            unknown.push(format!("{path} is a symlink or a submodule"));
            continue;
        }
        if is_attributes(path) && !surfaces.names(path) {
            unknown.push(format!(
                "changed path {path} needs a surface with exactly this path"
            ));
            continue;
        }
        match surfaces.mode(path) {
            None => unknown.push(format!("changed path {path} is in no surface")),
            Some(Mode::Locked) => changed.locked.push(path.to_owned()),
            Some(Mode::Exempt) => changed.exempt.push(path.to_owned()),
            Some(Mode::Driven) => {}
        }
    }
    if !unknown.is_empty() {
        return Err(refuse_all(3, unknown));
    }
    Ok(changed)
}

/// `path` as a file system that ignores case, Unicode form and invisible
/// characters compares it. It joins more than any one file system does.
///
/// What: folds each name by itself, because a character such as U+2100 folds
/// to text with a `/`, which would move the path out of a glob's reach.
/// Test: `paths_that_a_file_system_joins_have_one_key`.
fn folded(path: &str) -> String {
    let names: Vec<String> = path
        .split('/')
        .map(|name| folded_name(name).replace('/', "\u{2044}"))
        .collect();
    names.join("/")
}

fn folded_name(name: &str) -> String {
    name.nfkd()
        .filter(|c| !is_hidden(*c))
        .flat_map(char::to_lowercase) // U+1E9E has no upper-case form of its own
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .nfkd()
        .collect()
}

/// Refuse a path of either tree that is a locked path in another spelling, or
/// that another spelling would put into a locked surface (check 3).
///
/// Why: on a file system that ignores case, a checkout writes both to one
/// file or folder, so an exempt spelling could replace a rule or add one.
/// Test: `a_locked_path_in_another_spelling_is_refused`.
pub fn refuse_spellings(surfaces: &Surfaces, trees: [&[TreeFile]; 2]) -> Result<(), GateError> {
    let paths: BTreeSet<&str> = trees
        .into_iter()
        .flatten()
        .map(|file| file.path.as_str())
        .collect();
    let mut locked: BTreeMap<String, &str> = BTreeMap::new();
    for path in &paths {
        if surfaces.mode(path) == Some(Mode::Locked) {
            locked.entry(folded(path)).or_insert(path);
        }
    }
    let findings: Vec<String> = paths
        .iter()
        .filter_map(|path| {
            let key = folded(path);
            if let Some(rule) = locked.get(&key).filter(|rule| *rule != path) {
                return Some(format!(
                    "path {path} is another spelling of locked path {rule}"
                ));
            }
            if surfaces.mode(path) == Some(Mode::Locked) {
                return None;
            }
            let surface = surfaces.locked_spelling(&key)?;
            Some(format!(
                "path {path} is another spelling of a path in locked surface {surface:?}"
            ))
        })
        .collect();
    if findings.is_empty() {
        Ok(())
    } else {
        Err(refuse_all(3, findings))
    }
}

/// The raw files of `commit`, exempt paths included and marked.
///
/// What: a symlink or submodule among them is refused, because the gate does
/// not write it and the adapter would not see it. An exempt one is refused in
/// either commit, because each of them also runs with its exempt files. A tree
/// that names a file or a folder twice is refused, because a reader of the
/// first entry and a reader of the last one see different content.
/// Test: `a_tree_that_names_a_path_twice_is_refused`,
/// `a_link_or_submodule_in_the_tree_is_refused`.
pub fn tree_files(
    repo: &Repo,
    surfaces: &Surfaces,
    commit: &str,
) -> Result<Vec<TreeFile>, GateError> {
    let bad = || tool("git ls-tree printed an unknown format");
    let out = repo.read(&["ls-tree", "-r", "-t", "-z", "--full-tree", commit], None)?;
    let (mut files, mut ids) = (Vec::new(), Vec::new());
    let mut seen = BTreeSet::new();
    for entry in out.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let tab = entry.iter().position(|b| *b == b'\t').ok_or_else(bad)?;
        let head = std::str::from_utf8(&entry[..tab]).map_err(|_| bad())?;
        let path = plain_path(&entry[tab + 1..])?;
        let exempt = surfaces.mode(path) == Some(Mode::Exempt);
        let words: Vec<&str> = head.split(' ').collect();
        let [mode, kind, id] = words[..] else {
            return Err(bad());
        };
        if !seen.insert(path) {
            return Err(refuse(3, format!("the tree names path {path} twice")));
        }
        if kind == "tree" {
            continue;
        }
        if !is_plain(mode) {
            let kind = if exempt { "exempt path " } else { "" };
            return Err(refuse(
                3,
                format!("{kind}{path} is a symlink or a submodule"),
            ));
        }
        ids.push(id.to_owned());
        files.push((path.to_owned(), mode.to_owned(), exempt));
    }
    let blobs = repo.blobs(&ids)?;
    Ok(files
        .into_iter()
        .zip(blobs)
        .map(|((path, mode, exempt), bytes)| TreeFile {
            path,
            mode,
            exempt,
            bytes,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surfaces(list: &[(&str, Mode)]) -> Surfaces {
        let list: Vec<Surface> = list
            .iter()
            .map(|(glob, mode)| Surface {
                glob: (*glob).to_owned(),
                mode: *mode,
            })
            .collect();
        Surfaces::compile(&list).expect("globs compile")
    }

    #[test]
    fn the_strictest_surface_wins() {
        let s = surfaces(&[
            ("src/**", Mode::Exempt),
            ("src/rules/**", Mode::Driven),
            ("src/rules/table.txt", Mode::Locked),
            ("*.md", Mode::Exempt),
        ]);
        assert_eq!(s.mode("src/a.sh"), Some(Mode::Exempt));
        assert_eq!(s.mode("src/rules/a.sh"), Some(Mode::Driven));
        assert_eq!(s.mode("src/rules/table.txt"), Some(Mode::Locked));
        assert_eq!(s.mode("README.md"), Some(Mode::Exempt));
        assert_eq!(s.mode("other/README.md"), None, "* must not cross a /");
    }

    #[test]
    fn a_raw_diff_is_split_into_changes() {
        let out = b":100644 100755 aa bb M\0src/a b\0:000000 120000 00 cc A\0link\0";
        let changes = parse_changes(out).expect("parses");
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].path, b"src/a b");
        assert_eq!((changes[0].before, changes[0].after), ("100644", "100755"));
        assert!(!is_plain(changes[1].after));
        assert!(parse_changes(b"").expect("empty").is_empty());
        assert!(parse_changes(b"garbage\0x\0").is_err());
    }

    #[test]
    fn paths_that_a_file_system_joins_have_one_key() {
        for (one, other) in [
            ("src/Rule.py", "SRC/rule.PY"),
            ("src/caf\u{e9}", "src/cafe\u{301}"),
            ("src/stra\u{df}e", "src/STRASSE"),
            ("src/cla\u{1e9e}", "src/class"),
            ("src/ru\u{200c}le", "src/rule"),
        ] {
            assert_eq!(folded(one), folded(other), "{one} {other}");
        }
        assert_ne!(folded("src/a"), folded("src/b"));
        assert_eq!(folded("SRC/\u{2100}").matches('/').count(), 1);
    }

    #[test]
    fn a_locked_glob_that_cannot_be_folded_is_refused() {
        let compile = |glob: &str, mode| {
            Surfaces::compile(&[Surface {
                glob: glob.to_owned(),
                mode,
            }])
        };
        for glob in ["src/[A-Z]*", "src/?.sh", "src/\\*", "src/\u{ff0a}"] {
            let error = compile(glob, Mode::Locked).expect_err(glob);
            assert!(
                error.to_string().contains("a locked glob cannot"),
                "{error}"
            );
            compile(glob, Mode::Exempt).expect("only locked globs are folded");
        }
        let s = compile("Src/{Caf\u{e9},b}/*.sh", Mode::Locked).expect("folds");
        assert!(s.locked_spelling(&folded("src/CAFE\u{301}/X.SH")).is_some());
        assert!(s.locked_spelling(&folded("src/c/x.sh")).is_none());
        assert!(s.locked_spelling(&folded("src/b/c/x.sh")).is_none());
    }

    #[test]
    fn a_path_that_leaves_the_tree_is_refused() {
        assert!(plain_path(b"a/b.sh").is_ok());
        for raw in [&b"a/../b"[..], b"/a", b".git/config", b"a//b", b"\xff"] {
            assert_eq!(plain_path(raw).expect_err("refused").exit_code(), 1);
        }
    }
}
