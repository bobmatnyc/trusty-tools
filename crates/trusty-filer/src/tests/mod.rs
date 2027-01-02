//! Tests on disposable temporary folders. [`Fake`] answers like the running
//! system except where a test sets an answer.

mod apply;
mod cloud;
mod facts;
mod folder_times;
mod plan;
mod receipt;
mod rules;
mod system;
mod undo;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::{File, Metadata};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use tempfile::TempDir;

use crate::host::{Entry, Host, Os, Volume};
use crate::plan::plan_on;
use crate::rules::{Match, Rule};
use crate::{FilerError, Job, Mtime, Op, Organize, Plan, Scope, SkipReason};

/// 2026-03-05T00:00:00Z.
const MARCH: u64 = 1_772_668_800;

type OnRename = Box<dyn Fn(usize, &Path, &Path) -> io::Result<()>>;
type OnPath = Box<dyn Fn(&Path) -> io::Result<()>>;

/// [`Os`] with set answers.
#[derive(Default)]
struct Fake {
    dataless: Vec<PathBuf>,
    cloud: Vec<PathBuf>,
    cloud_error: Option<PathBuf>,
    volumes: Vec<(PathBuf, Result<Volume, String>)>,
    /// Runs before the rename with its number, from 0; an error replaces it.
    before_rename: Option<OnRename>,
    /// Runs after the rename.
    after_rename: Option<OnRename>,
    renames: Cell<usize>,
    /// Runs before a folder is removed; an error replaces the removal.
    before_remove: Option<OnPath>,
    /// Runs before a folder's mtime is set; an error replaces the set.
    before_set_mtime: Option<OnPath>,
    /// The number, from 0, of the receipt line that is cut in half and fails.
    torn_line: Option<usize>,
    lines: Cell<usize>,
}

impl Host for Fake {
    fn volume(&self, dir: &Path) -> Result<Volume, String> {
        match self.volumes.iter().find(|(p, _)| dir.starts_with(p)) {
            Some((_, answer)) => answer.clone(),
            None => Os.volume(dir),
        }
    }

    fn cloud_root(&self, dir: &Path) -> Result<Option<PathBuf>, String> {
        if self
            .cloud_error
            .as_deref()
            .is_some_and(|p| dir.starts_with(p))
        {
            return Err("no answer".into());
        }
        Ok(self.cloud.iter().find(|p| dir.starts_with(p)).cloned())
    }

    fn is_dataless(&self, path: &Path, _meta: &Metadata) -> bool {
        self.dataless.iter().any(|p| p == path)
    }

    fn has_bundle_bit(&self, dir: &Path) -> Result<bool, String> {
        Os.has_bundle_bit(dir)
    }

    fn rename(&self, from: Entry<'_>, to: Entry<'_>) -> io::Result<()> {
        let n = self.renames.get();
        self.renames.set(n + 1);
        if let Some(hook) = &self.before_rename {
            hook(n, from.path, to.path)?;
        }
        Os.rename(from, to)?;
        match &self.after_rename {
            Some(hook) => hook(n, from.path, to.path),
            None => Ok(()),
        }
    }

    fn remove_dir(&self, dir: Entry<'_>) -> io::Result<()> {
        if let Some(hook) = &self.before_remove {
            hook(dir.path)?;
        }
        Os.remove_dir(dir)
    }

    fn append(&self, file: &mut File, line: &[u8]) -> io::Result<()> {
        let n = self.lines.get();
        self.lines.set(n + 1);
        if self.torn_line == Some(n) {
            file.write_all(&line[..line.len() / 2])?;
            return Err(io::Error::other("disk full"));
        }
        Os.append(file, line)
    }

    fn set_mtime(&self, dir: &File, path: &Path, to: Mtime) -> io::Result<()> {
        if let Some(hook) = &self.before_set_mtime {
            hook(path)?;
        }
        Os.set_mtime(dir, path, to)
    }
}

/// A granted folder `root` and a place for receipts outside it.
struct Tree {
    root: PathBuf,
    receipts: PathBuf,
    _dirs: (TempDir, TempDir),
}

impl Tree {
    fn new(files: &[(&str, &str)]) -> Self {
        let dirs = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let tree = Self {
            root: dirs.0.path().canonicalize().unwrap(),
            receipts: dirs.1.path().canonicalize().unwrap(),
            _dirs: dirs,
        };
        for (rel, content) in files {
            tree.write(rel, content);
        }
        tree
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// Writes a file dated 2026-03-05, with its folders.
    fn write(&self, rel: &str, content: &str) {
        let path = self.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        self.date(rel, MARCH);
    }

    fn date(&self, rel: &str, unix: u64) {
        std::fs::File::options()
            .write(true)
            .open(self.at(rel))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(unix))
            .unwrap();
    }

    fn scope(&self) -> Scope {
        Scope::new([&self.root]).unwrap()
    }

    fn receipt(&self) -> PathBuf {
        self.receipts.join("receipt.jsonl")
    }

    /// Every entry: a file with its content, a folder or a link as a tag.
    fn state(&self) -> BTreeMap<String, String> {
        fn add(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                let meta = path.symlink_metadata().unwrap();
                if meta.is_symlink() {
                    out.insert(rel, "<link>".into());
                } else if meta.is_dir() {
                    out.insert(rel, "<dir>".into());
                    add(root, &path, out);
                } else {
                    out.insert(rel, std::fs::read_to_string(&path).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        add(&self.root, &self.root, &mut out);
        out
    }

    /// A job from the whole tree into the tree.
    fn job(&self, rules: &[Rule]) -> Job {
        self.job_between(&[""], "", rules)
    }

    fn job_between(&self, sources: &[&str], target: &str, rules: &[Rule]) -> Job {
        // `join("")` would add a trailing slash.
        let folder = |rel: &str| {
            if rel.is_empty() {
                self.root.clone()
            } else {
                self.at(rel)
            }
        };
        Job::Organize(Organize {
            sources: sources.iter().map(|s| folder(s)).collect(),
            target: folder(target),
            rules: rules.to_vec(),
        })
    }

    fn plan(&self, rules: &[Rule]) -> Plan {
        plan_on(&Fake::default(), &self.scope(), &self.job(rules)).unwrap()
    }

    /// Why the entry at `rel` stays, by the plan.
    fn reason<'a>(&self, plan: &'a Plan, rel: &str) -> Option<&'a SkipReason> {
        let path = self.at(rel);
        plan.skipped
            .iter()
            .find(|s| s.path == path)
            .map(|s| &s.reason)
    }
}

/// The planned moves as `from -> to`, relative to the tree.
fn moves(tree: &Tree, plan: &Plan) -> Vec<(String, String)> {
    let rel = |p: &Path| p.strip_prefix(&tree.root).unwrap().display().to_string();
    plan.ops
        .iter()
        .filter_map(|op| match op {
            Op::Move { from, to, .. } => Some((rel(from), rel(to))),
            Op::MakeDir { .. } => None,
        })
        .collect()
}

fn pair(from: &str, to: &str) -> (String, String) {
    (from.into(), to.into())
}

fn by_extension(extension: &str, into: &str) -> Rule {
    Rule {
        when: Match {
            extensions: vec![extension.into()],
            ..Match::default()
        },
        into: into.into(),
    }
}

fn by_glob(glob: &str, into: &str) -> Rule {
    Rule {
        when: Match {
            glob: Some(glob.into()),
            ..Match::default()
        },
        into: into.into(),
    }
}

fn assert_refused<T: std::fmt::Debug>(result: Result<T, FilerError>, part: &str) {
    match result {
        Err(e @ FilerError::Refused { .. }) => {
            assert!(e.to_string().contains(part), "wrong reason: {e}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}
