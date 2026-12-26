//! Read-only git access to the candidate's repository.
//!
//! Why: a replace ref, a graft, a commit-graph, a user's git config, an
//! attribute filter, an inherited `GIT_DIR` or a `git` in the candidate's own
//! folder could each show the gate something else than the commit holds.
//! What: [`Repo`] runs plumbing commands of a `git` from a fixed folder, with
//! a cleared environment and no config beyond the repository's own. Replace
//! refs, grafts, the commit-graph, `core.worktree` and every transport are
//! off. Blob bytes come from `git cat-file`, which applies no filter.
//!
//! The gate trusts the object store: git does not compare a loose object with
//! its id when it reads it, and neither does the gate. `git fsck` does.
//! Test: `changes.rs` unit tests and `tests/rule_gate_check.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::error::{GateError, tool};
use super::host::{self, Ended};

const TIMEOUT: Duration = Duration::from_secs(60);
/// The most one git command may print: every file of one commit.
const MAX_OUTPUT: u64 = 512 * 1024 * 1024;

/// The candidate's repository.
#[derive(Debug)]
pub struct Repo {
    program: PathBuf,
    top: PathBuf,
}

fn failed(what: &str, out: &Ended) -> GateError {
    tool(format!("{what}: {}: {}", out.status, out.stderr))
}

impl Repo {
    /// The repository that holds `dir`.
    ///
    /// What: the nearest folder at or above `dir` with a `.git` entry. Git is
    /// not asked, because `core.worktree` would change its answer.
    /// Test: `a_moved_work_tree_setting_is_ignored`.
    pub fn open(dir: &Path) -> Result<Self, GateError> {
        let dir = dir
            .canonicalize()
            .map_err(|e| tool(format!("cannot resolve {}: {e}", dir.display())))?;
        let top = dir
            .ancestors()
            .find(|folder| folder.join(".git").exists())
            .ok_or_else(|| tool("not inside a git work tree"))?;
        Ok(Self {
            program: host::program("git")?,
            top: top.to_owned(),
        })
    }

    fn git(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<Ended, GateError> {
        let mut cmd = Command::new(&self.program);
        cmd.env_clear()
            .env("PATH", host::TOOL_FOLDERS.join(":"))
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_GRAFT_FILE", "/dev/null")
            // A partial clone would fetch a missing object: no network here.
            .env("GIT_ALLOW_PROTOCOL", "none")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_DIR", self.top.join(".git"))
            .env("GIT_WORK_TREE", &self.top)
            .current_dir(&self.top)
            // A commit-graph file can claim other parents than the commit has.
            .args(["-c", "core.commitGraph=false"])
            .args(args)
            .stdin(std::process::Stdio::null());
        let verb = args.first().copied().unwrap_or_default();
        host::run(&format!("git {verb}"), cmd, input, TIMEOUT, MAX_OUTPUT)
    }

    /// The root of the work tree.
    pub fn top(&self) -> &Path {
        &self.top
    }

    /// Run git and return its stdout; a non-zero exit is a tool error.
    pub fn read(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>, GateError> {
        let out = self.git(args, input)?;
        if !out.status.success() {
            let verb = args.first().copied().unwrap_or_default();
            return Err(failed(&format!("git {verb} failed"), &out));
        }
        Ok(out.stdout)
    }

    /// The full id of the commit `name` stands for.
    pub fn commit(&self, name: &str) -> Result<String, GateError> {
        if name.is_empty() || name.starts_with('-') {
            return Err(tool(format!("{name:?} is not a commit name")));
        }
        let spec = format!("{name}^{{commit}}");
        let out = git(
            &self.top,
            &["rev-parse", "--verify", "--quiet", &spec],
            None,
        )?;
        if !out.status.success() {
            return Err(tool(format!(
                "commit {name:?} was not found in {}",
                self.top.display()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    /// Whether `ancestor` is `commit` or one of its ancestors.
    pub fn is_ancestor(&self, ancestor: &str, commit: &str) -> Result<bool, GateError> {
        let args = ["merge-base", "--is-ancestor", ancestor, commit];
        let out = self.git(&args, None)?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failed("git merge-base failed", &out)),
        }
    }

    /// The raw bytes of each blob id, in order.
    pub fn blobs(&self, ids: &[String]) -> Result<Vec<Vec<u8>>, GateError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut request = ids.join("\n").into_bytes();
        request.push(b'\n');
        let out = self.read(&["cat-file", "--batch"], Some(request))?;
        let mut rest = out.as_slice();
        let mut blobs = Vec::with_capacity(ids.len());
        for id in ids {
            let (bytes, after) = split_blob(rest, id)
                .ok_or_else(|| tool(format!("git has no readable blob {id}")))?;
            blobs.push(bytes.to_vec());
            rest = after;
        }
        Ok(blobs)
    }
}

/// Split one `<id> blob <size>\n<bytes>\n` answer of `cat-file --batch` off.
///
/// Test: `a_batch_answer_is_split_by_its_size`.
fn split_blob<'a>(out: &'a [u8], id: &str) -> Option<(&'a [u8], &'a [u8])> {
    let end = out.iter().position(|b| *b == b'\n')?;
    let header = std::str::from_utf8(&out[..end]).ok()?;
    let size = header.strip_prefix(id)?.strip_prefix(" blob ")?;
    let size: usize = size.parse().ok()?;
    let body = &out[end + 1..];
    let after = body.get(size..)?.strip_prefix(b"\n")?;
    Some((&body[..size], after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_answer_is_split_by_its_size() {
        let out = b"ab blob 3\nx\ny\ncd blob 0\n\n";
        let (first, rest) = split_blob(out, "ab").expect("first");
        assert_eq!(first, b"x\ny");
        let (second, rest) = split_blob(rest, "cd").expect("second");
        assert!(second.is_empty() && rest.is_empty());
        assert!(split_blob(b"ab missing\n", "ab").is_none());
        assert!(split_blob(b"ab blob 9\nx\n", "ab").is_none());
        assert!(split_blob(b"ab tree 1\nx\n", "ab").is_none());
    }

    #[test]
    fn an_option_is_not_a_commit_name() {
        let repo = Repo {
            program: PathBuf::from("/nonexistent/git"),
            top: PathBuf::from("/"),
        };
        for name in ["", "--all", "-h"] {
            assert_eq!(repo.commit(name).expect_err("refused").exit_code(), 2);
        }
    }
}
