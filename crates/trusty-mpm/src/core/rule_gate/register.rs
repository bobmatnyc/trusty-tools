//! The rule register: which rule owns which locked file, at which version.
//!
//! Why: no tool can prove that changed code still means the same rule. So
//! every byte of every locked file belongs to a rule with a version and a
//! scope, and a change of any of them is a change of that rule.
//! What: [`read`] checks the register of one commit against that commit's
//! files. [`changes`] compares two of them field by field and lists every
//! difference as a [`Change`]. All refusals here are check 7, except a path in
//! no surface (check 3).
//! Test: this file's unit tests; `tests/rule_gate_exact.rs`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use super::approval::{Change, State};
use super::changes::{Surfaces, TreeFile};
use super::error::{GateError, is_plain, refuse, refuse_all};
use super::pin::Pin;
use super::policy::Mode;
use super::policy_files::sha256_hex;

const FORMAT: &str = "trusty-rules-register/1";
/// The rule name of the register's own entry in an approval. A rule id cannot
/// have a parenthesis.
pub const REGISTER_RULE: &str = "(register)";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterFile {
    format: String,
    /// The name of this repository.
    repository: String,
    rules: Vec<Entry>,
}

/// One rule, default or setting.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    version: u64,
    scope: String,
    /// Exact paths, no patterns.
    files: Vec<String>,
}

/// The mode and digest of one file.
type Content = (String, String);

/// The register of one commit, checked against that commit's files.
#[derive(Debug)]
pub struct Snapshot {
    rules: BTreeMap<String, Entry>,
    /// Every locked file.
    files: BTreeMap<String, Content>,
}

fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn parse(bytes: &[u8]) -> Result<RegisterFile, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "is not UTF-8")?;
    let file: RegisterFile = toml::from_str(text).map_err(|e| format!("is malformed: {e}"))?;
    if file.format != FORMAT {
        return Err(format!("has format {:?}, not {FORMAT:?}", file.format));
    }
    Ok(file)
}

/// The register of `side` with every locked file of `tree`.
///
/// What: refuses a path in no surface, a repeated or malformed id, an empty or
/// hidden text, a file that is listed twice, absent or not locked, and a
/// locked file no rule lists. `side` names the commit in a finding.
/// Test: `a_register_that_does_not_fit_its_tree_is_refused`.
pub fn read(
    side: &str,
    pin: &Pin,
    surfaces: &Surfaces,
    tree: &[TreeFile],
) -> Result<Snapshot, GateError> {
    let unnamed: Vec<String> = tree
        .iter()
        .filter(|file| surfaces.mode(&file.path).is_none())
        .map(|file| format!("{side}: path {} is in no surface", file.path))
        .collect();
    if !unnamed.is_empty() {
        return Err(refuse_all(3, unnamed));
    }
    let path = &pin.register;
    let found = tree
        .iter()
        .find(|file| file.path == *path)
        .ok_or_else(|| refuse(7, format!("{side}: the register {path} is missing")))?;
    let register =
        parse(&found.bytes).map_err(|fault| refuse(7, format!("{side}: {path} {fault}")))?;

    let files: BTreeMap<String, Content> = tree
        .iter()
        .filter(|file| surfaces.mode(&file.path) == Some(Mode::Locked))
        .map(|file| {
            let content = (file.mode.clone(), sha256_hex(&file.bytes));
            (file.path.clone(), content)
        })
        .collect();

    let mut findings = Vec::new();
    if register.repository != pin.repository.name {
        findings.push(format!(
            "{path} is for repository {:?}, but the pin names {:?}",
            register.repository, pin.repository.name
        ));
    }
    let mut owned: BTreeSet<&str> = BTreeSet::from([path.as_str()]);
    let mut rules = BTreeMap::new();
    for entry in &register.rules {
        findings.extend(entry_faults(entry, path, &files));
        owned.extend(entry.files.iter().map(String::as_str));
        if rules.insert(entry.id.clone(), entry.clone()).is_some() {
            findings.push(format!("rule id {} is used twice in {path}", entry.id));
        }
    }
    for file in files.keys().filter(|file| !owned.contains(file.as_str())) {
        findings.push(format!("locked path {file} belongs to no rule in {path}"));
    }
    if findings.is_empty() {
        Ok(Snapshot { rules, files })
    } else {
        let named = findings.into_iter().map(|f| format!("{side}: {f}"));
        Err(refuse_all(7, named.collect()))
    }
}

fn entry_faults(entry: &Entry, register: &str, files: &BTreeMap<String, Content>) -> Vec<String> {
    let id = &entry.id;
    let mut faults = Vec::new();
    if !is_id(id) {
        faults.push(format!(
            "rule id {id:?} is not made of letters, digits, . _ -"
        ));
    }
    if entry.scope.trim().is_empty() || !is_plain(&entry.scope) {
        faults.push(format!(
            "rule {id} has an empty scope or one with hidden characters"
        ));
    }
    if entry.version == 0 {
        faults.push(format!("rule {id} has version 0; the first version is 1"));
    }
    if entry.files.is_empty() {
        faults.push(format!("rule {id} lists no file"));
    }
    let mut seen = BTreeSet::new();
    for file in &entry.files {
        if !seen.insert(file) {
            faults.push(format!("rule {id} lists {file} twice"));
        }
        if file == register {
            faults.push(format!("rule {id} lists the register itself"));
        } else if !files.contains_key(file) {
            faults.push(format!(
                "rule {id} lists {file}, which is not a locked file"
            ));
        } else if !is_plain(file) {
            faults.push(format!(
                "rule {id} lists {file}, which has hidden characters"
            ));
        }
    }
    faults
}

impl Snapshot {
    /// What `rule` says about `path` in this commit, if it owns the file.
    fn state(&self, rule: &str, path: &str) -> Option<State> {
        let entry = self.rules.get(rule)?;
        let (mode, sha256) = self.files.get(path)?;
        entry.files.iter().any(|f| f == path).then(|| State {
            version: Some(entry.version),
            scope: Some(entry.scope.clone()),
            mode: mode.clone(),
            sha256: sha256.clone(),
        })
    }

    fn register_state(&self, path: &str) -> Option<State> {
        let (mode, sha256) = self.files.get(path)?;
        Some(State {
            version: None,
            scope: None,
            mode: mode.clone(),
            sha256: sha256.clone(),
        })
    }

    fn files_of(&self, rule: &str) -> BTreeSet<&str> {
        self.rules
            .get(rule)
            .into_iter()
            .flat_map(|entry| entry.files.iter().map(String::as_str))
            .collect()
    }
}

/// Every difference between two commits, one per rule and path.
///
/// What: every locked file has an owner on both sides ([`read`]), so each
/// changed, added, removed or renamed one is listed, and so is a rule whose
/// version or scope alone changed. A rule that differs in its scope, its file
/// list or a file must have a higher version.
/// Test: `a_change_under_the_same_version_is_refused`,
/// `every_kind_of_difference_is_listed`.
pub fn changes(old: &Snapshot, new: &Snapshot, register: &str) -> Result<Vec<Change>, GateError> {
    let findings: Vec<String> = old
        .rules
        .iter()
        .filter_map(|(id, was)| Some((was, new.rules.get(id)?)))
        .flat_map(|(was, is)| version_faults(old, new, was, is))
        .collect();
    if findings.is_empty() {
        Ok(differences(old, new, register))
    } else {
        Err(refuse_all(7, findings))
    }
}

/// As [`changes`], but versions may go back, as they do in a rollback.
///
/// Test: `every_kind_of_difference_is_listed`.
pub fn differences(old: &Snapshot, new: &Snapshot, register: &str) -> Vec<Change> {
    let mut list = Vec::new();
    let (before, after) = (old.register_state(register), new.register_state(register));
    if before != after {
        list.push(Change {
            rule: REGISTER_RULE.into(),
            path: register.into(),
            old: before,
            new: after,
        });
    }
    let ids: BTreeSet<&String> = old.rules.keys().chain(new.rules.keys()).collect();
    for id in ids {
        for path in old.files_of(id).union(&new.files_of(id)) {
            let (before, after) = (old.state(id, path), new.state(id, path));
            if before != after {
                list.push(Change {
                    rule: id.clone(),
                    path: (*path).to_owned(),
                    old: before,
                    new: after,
                });
            }
        }
    }
    list
}

/// Why the version of a rule that is in both commits is not right.
fn version_faults(old: &Snapshot, new: &Snapshot, was: &Entry, is: &Entry) -> Vec<String> {
    if is.version > was.version {
        return Vec::new();
    }
    let id = &was.id;
    let (from, to) = (was.version, is.version);
    let mut what = Vec::new();
    if to < from {
        what.push("the version goes back".to_owned());
    }
    if was.scope != is.scope {
        what.push(format!(
            "the scope changed from {:?} to {:?}",
            was.scope, is.scope
        ));
    }
    let (had, has) = (old.files_of(id), new.files_of(id));
    for path in had.union(&has) {
        if had.contains(path) != has.contains(path) || old.files.get(*path) != new.files.get(*path)
        {
            what.push(format!("path {path} changed"));
        }
    }
    what.into_iter()
        .map(|w| format!("rule {id}: {w}, but its version did not go up (old {from}, new {to})"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::pin::tests::pin;
    use super::*;

    const REGISTER: &str = "rules/register.toml";

    fn entry(id: &str, version: u64, scope: &str, files: &[&str]) -> String {
        format!(
            "[[rules]]\nid = {id:?}\nversion = {version}\nscope = {scope:?}\nfiles = {files:?}\n"
        )
    }

    fn register(entries: &[String]) -> String {
        format!(
            "format = \"trusty-rules-register/1\"\nrepository = \"parcels-engine\"\n{}",
            entries.concat()
        )
    }

    fn snapshot(register: &str, files: &[(&str, &str)]) -> Result<Snapshot, GateError> {
        let pin = pin();
        let surfaces = Surfaces::compile(&pin.surfaces).expect("globs");
        let tree: Vec<TreeFile> = files
            .iter()
            .chain(&[(REGISTER, register)])
            .map(|(path, text)| TreeFile {
                path: (*path).to_owned(),
                mode: "100644".into(),
                exempt: false,
                bytes: text.as_bytes().to_vec(),
            })
            .collect();
        read("candidate", &pin, &surfaces, &tree)
    }

    #[test]
    fn a_register_that_does_not_fit_its_tree_is_refused() {
        let files = [("src/a", "1"), ("notes/x", "free")];
        let good = register(&[entry("R-1", 1, "all", &["src/a"])]);
        snapshot(&good, &files).expect("fits");
        for (from, to, needle) in [
            ("version = 1", "version = 0", "rule R-1 has version 0"),
            (
                "version = 1",
                "version = 1\nnote = 1",
                "rules/register.toml is malformed",
            ),
            ("register/1", "register/2", "has format"),
            ("parcels-engine", "letters", "is for repository \"letters\""),
            ("\"R-1\"", "\"R 1\"", "rule id \"R 1\""),
            ("\"all\"", "\" \"", "empty scope"),
            ("\"all\"", "\"a\\u202Eb\"", "hidden characters"),
            ("\"all\"", "\"a\\u00ADb\"", "hidden characters"),
            ("[\"src/a\"]", "[]", "rule R-1 lists no file"),
            ("[\"src/a\"]", "[\"src/a\", \"src/a\"]", "lists src/a twice"),
            (
                "[\"src/a\"]",
                "[\"src/a\", \"src/b\"]",
                "src/b, which is not a locked",
            ),
            (
                "[\"src/a\"]",
                "[\"src/a\", \"notes/x\"]",
                "notes/x, which is not a locked",
            ),
            (
                "[\"src/a\"]",
                "[\"rules/register.toml\"]",
                "the register itself",
            ),
        ] {
            assert!(good.contains(from), "{from}");
            let error = snapshot(&good.replace(from, to), &files).expect_err(needle);
            assert!(
                error.to_string().starts_with("REFUSE check 7: candidate: "),
                "{error}"
            );
            assert!(error.to_string().contains(needle), "{needle}: {error}");
        }
        let twice = register(&[
            entry("R-1", 1, "all", &["src/a"]),
            entry("R-1", 2, "all", &["src/a"]),
        ]);
        let error = snapshot(&twice, &files).expect_err("a repeated id");
        assert!(
            error.to_string().contains("rule id R-1 is used twice"),
            "{error}"
        );
        let error = snapshot(&good, &[("src/a", "1"), ("src/b", "2")]).expect_err("unowned");
        assert!(
            error.to_string().contains("src/b belongs to no rule"),
            "{error}"
        );
        let error = snapshot(&good, &[("src/a", "1"), ("lib/b", "2")]).expect_err("unnamed");
        assert_eq!(
            error.to_string(),
            "REFUSE check 3: candidate: path lib/b is in no surface"
        );
    }

    #[test]
    fn a_change_under_the_same_version_is_refused() {
        let both = [("src/a", "1"), ("src/b", "2")];
        let r2 = || entry("R-2", 1, "all", &["src/a", "src/b"]);
        let old = register(&[entry("R-1", 2, "all", &["src/a"]), r2()]);
        let old = snapshot(&old, &both).expect("old");
        for (version, scope, owned, files, needle) in [
            (
                2,
                "more",
                &["src/a"][..],
                both,
                "the scope changed from \"all\" to \"more\"",
            ),
            (
                2,
                "all",
                &["src/a"][..],
                [("src/a", "9"), ("src/b", "2")],
                "R-1: path src/a changed",
            ),
            (
                2,
                "all",
                &["src/a", "src/b"][..],
                both,
                "R-1: path src/b changed",
            ),
            (1, "all", &["src/a"][..], both, "R-1: the version goes back"),
        ] {
            let new = register(&[entry("R-1", version, scope, owned), r2()]);
            let new = snapshot(&new, &files).expect("new");
            let error = changes(&old, &new, REGISTER).expect_err(needle);
            assert!(error.to_string().starts_with("REFUSE check 7: "), "{error}");
            assert!(error.to_string().contains(needle), "{needle}: {error}");
        }
    }

    #[test]
    fn every_kind_of_difference_is_listed() {
        let old = register(&[
            entry("R-1", 1, "all", &["src/a"]),
            entry("R-2", 1, "all", &["src/b"]),
            entry("R-3", 1, "all", &["src/c"]),
            entry("R-4", 1, "all", &["src/d"]),
        ]);
        let new = register(&[
            entry("R-1", 2, "more", &["src/a"]),
            entry("R-3", 2, "all", &["src/e"]),
            entry("R-4", 1, "all", &["src/d"]),
            entry("R-5", 1, "all", &["src/d"]),
        ]);
        let old = snapshot(
            &old,
            &[
                ("src/a", "1"),
                ("src/b", "2"),
                ("src/c", "3"),
                ("src/d", "4"),
            ],
        )
        .expect("old");
        let new = snapshot(&new, &[("src/a", "1"), ("src/e", "3"), ("src/d", "4")]).expect("new");
        let list = changes(&old, &new, REGISTER).expect("versions are right");
        let shown: Vec<_> = list
            .iter()
            .map(|c| {
                (
                    c.rule.as_str(),
                    c.path.as_str(),
                    c.old.is_some(),
                    c.new.is_some(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                (REGISTER_RULE, REGISTER, true, true),
                ("R-1", "src/a", true, true),  // scope only
                ("R-2", "src/b", true, false), // removed
                ("R-3", "src/c", true, false), // renamed: both paths
                ("R-3", "src/e", false, true),
                ("R-5", "src/d", false, true), // new, on an old file
            ]
        );
        assert!(changes(&old, &old, REGISTER).expect("same").is_empty());
        assert_eq!(differences(&new, &old, REGISTER).len(), list.len());
    }
}
