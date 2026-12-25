//! Read-only git access to the candidate's repository.
//!
//! Why: the gate must judge the bytes a commit names. A replace ref, a graft,
//! a user's git config, an attribute filter or an inherited `GIT_DIR` could
//! each show it something else.
//! What: [`Repo`] runs plumbing commands with a cleared environment, no
//! config beyond the repository's own, no replace refs and no transport. Blob
//! bytes come from `git cat-file`, which applies no filter.
//! Test: `changes.rs` unit tests and `tests/rule_gate_check.rs`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::error::{GateError, tool};
use crate::core::bounded_proc::{RawOutput, run_bounded_raw};

const TIMEOUT: Duration = Duration::from_secs(60);

/// The candidate's repository.
#[derive(Debug)]
pub struct Repo {
    top: PathBuf,
}

/// The first line of `bytes`, trimmed, for a message or an id.
fn line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.lines().next().unwrap_or_default().trim().to_owned()
}

fn git(dir: &Path, args: &[&str], input: Option<Vec<u8>>) -> Result<RawOutput, GateError> {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", "/dev/null")
        // A partial clone would fetch a missing object: the gate uses no network.
        .env("GIT_ALLOW_PROTOCOL", "none")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null());
    let verb = args.first().copied().unwrap_or_default();
    run_bounded_raw(cmd, input, TIMEOUT).map_err(|e| tool(format!("git {verb} {e}")))
}

fn failed(what: &str, out: &RawOutput) -> GateError {
    tool(format!("{what}: {}: {}", out.status, line(&out.stderr)))
}

impl Repo {
    /// The repository that holds `dir`.
    pub fn open(dir: &Path) -> Result<Self, GateError> {
        let out = git(dir, &["rev-parse", "--show-toplevel"], None)?;
        if !out.status.success() {
            return Err(failed("not inside a git work tree", &out));
        }
        let mut path = out.stdout;
        if path.last() == Some(&b'\n') {
            path.pop();
        }
        #[cfg(unix)]
        let top = {
            use std::os::unix::ffi::OsStrExt as _;
            PathBuf::from(OsStr::from_bytes(&path))
        };
        #[cfg(not(unix))]
        let top = PathBuf::from(OsStr::new(&String::from_utf8_lossy(&path).into_owned()));
        Ok(Self { top })
    }

    /// The root of the work tree.
    pub fn top(&self) -> &Path {
        &self.top
    }

    /// Run git and return its stdout; a non-zero exit is a tool error.
    pub fn read(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<Vec<u8>, GateError> {
        let out = git(&self.top, args, input)?;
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
        Ok(line(&out.stdout))
    }

    /// Whether `ancestor` is `commit` or one of its ancestors.
    pub fn is_ancestor(&self, ancestor: &str, commit: &str) -> Result<bool, GateError> {
        let args = ["merge-base", "--is-ancestor", ancestor, commit];
        let out = git(&self.top, &args, None)?;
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
            top: PathBuf::from("/"),
        };
        for name in ["", "--all", "-h"] {
            assert_eq!(repo.commit(name).expect_err("refused").exit_code(), 2);
        }
    }
}
