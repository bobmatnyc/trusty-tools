//! Run the signed adapter over the files of one commit.
//!
//! Why: the gate judges results, so it must run the rule code of both commits
//! on the same inputs.
//! What: [`run`] writes the commit's files and the verified adapter into a
//! fresh temporary folder and starts `adapter_command` there, with the tree's
//! path as last argument. The adapter reads one JSON line per input on stdin
//! and prints one JSON line per result. It gets a cleared environment and no
//! inherited handle. When it ends, at the time limit, or when a signal stops
//! the check, its process group is killed. This is not a sandbox: the code runs
//! with the caller's rights, and a child that starts its own process group
//! stays.
//! Test: this file's unit tests; `an_adapter_that_hangs_is_killed_with_its_children`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::changes::TreeFile;
use super::error::{GateError, tool};
use super::host;
use super::policy::{Input, Ruleset};
use super::policy_files::PolicyFiles;
use super::stop;

/// The most one adapter run may print.
const MAX_OUTPUT: u64 = 16 * 1024 * 1024;

#[derive(Serialize)]
struct RequestLine<'a> {
    id: usize,
    input: &'a Input,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultLine {
    id: usize,
    result: i64,
}

/// The adapter's result for each input, in the order of `inputs`.
///
/// What: `with_exempt` also writes the exempt files of `tree`.
///
/// # Errors
///
/// [`GateError::Tool`] when the adapter fails, runs too long, or prints
/// anything but exactly one whole number per input.
pub fn run(
    rules: &Ruleset,
    files: &PolicyFiles,
    tree: &[TreeFile],
    with_exempt: bool,
    inputs: &[Input],
    limit: Duration,
) -> Result<Vec<i64>, GateError> {
    let io = |e: std::io::Error| tool(format!("cannot prepare the adapter run: {e}"));
    let scratch = host::private_dir()?;
    // canonicalize: macOS's temporary folder sits behind a symlink.
    let root = scratch.path().canonicalize().map_err(io)?;
    let (tree_dir, policy_dir, home) = (root.join("tree"), root.join("policy"), root.join("home"));
    for dir in [&tree_dir, &policy_dir, &home] {
        fs::create_dir(dir).map_err(io)?;
    }
    for file in tree.iter().filter(|file| with_exempt || !file.exempt) {
        write_file(&tree_dir, &file.path, &file.bytes, file.mode == "100755")?;
    }
    for (path, bytes) in &files.adapter {
        write_file(&policy_dir, path, bytes, true)?;
    }

    let Some((program, args)) = rules.adapter_command.split_first() else {
        return Err(tool("adapter_command is empty"));
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .arg(&tree_dir)
        .current_dir(&policy_dir)
        .env_clear()
        .env("PATH", host::TOOL_FOLDERS.join(":"))
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("LC_ALL", "C")
        .env("TZ", "UTC");
    let out = host::run(
        "the adapter",
        cmd,
        Some(request(inputs)?),
        limit,
        MAX_OUTPUT,
    )?;
    if !out.status.success() {
        return Err(tool(format!(
            "the adapter failed, {}: {}",
            out.status, out.stderr
        )));
    }
    results(&String::from_utf8_lossy(&out.stdout), inputs.len())
}

fn request(inputs: &[Input]) -> Result<Vec<u8>, GateError> {
    let mut out = Vec::new();
    for (id, input) in inputs.iter().enumerate() {
        serde_json::to_writer(&mut out, &RequestLine { id, input })
            .map_err(|e| tool(format!("cannot encode an input: {e}")))?;
        out.push(b'\n');
    }
    Ok(out)
}

/// Test: `only_one_whole_number_per_input_is_accepted`.
fn results(stdout: &str, count: usize) -> Result<Vec<i64>, GateError> {
    let mut by_id = BTreeMap::new();
    for line in stdout.lines().filter(|l| !l.trim().is_empty()) {
        let row: ResultLine = serde_json::from_str(line)
            .map_err(|e| tool(format!("the adapter printed {line:?}: {e}")))?;
        if row.id >= count || by_id.insert(row.id, row.result).is_some() {
            return Err(tool(format!(
                "the adapter printed an unknown or repeated id {}",
                row.id
            )));
        }
    }
    if by_id.len() != count {
        return Err(tool(format!(
            "the adapter answered {} of {count} inputs",
            by_id.len()
        )));
    }
    Ok(by_id.into_values().collect())
}

/// Write one new file under `root`. An existing file is an error: two paths
/// that differ only in case would otherwise overwrite each other.
fn write_file(root: &Path, path: &str, bytes: &[u8], executable: bool) -> Result<(), GateError> {
    stop::proceed()?;
    let io = |e: std::io::Error| tool(format!("cannot write {path}: {e}"));
    let target = root.join(path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(io)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(if executable { 0o700 } else { 0o600 });
    }
    #[cfg(not(unix))]
    let _ = executable;
    options
        .open(&target)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_whole_number_per_input_is_accepted() {
        let good = "{\"id\":1,\"result\":7}\n\n{\"id\":0,\"result\":-3}\n";
        assert_eq!(results(good, 2).expect("accepted"), vec![-3, 7]);
        for bad in [
            "",
            "{\"id\":0,\"result\":1}\n",
            "{\"id\":0,\"result\":1}\n{\"id\":0,\"result\":1}\n",
            "{\"id\":0,\"result\":1}\n{\"id\":2,\"result\":1}\n",
            "{\"id\":0,\"result\":1}\n{\"id\":1,\"result\":1.5}\n",
            "{\"id\":0,\"result\":1}\n{\"id\":1,\"result\":\"1\"}\n",
            "{\"id\":0,\"result\":1}\n{\"id\":1,\"result\":1,\"note\":2}\n",
            "{\"id\":0,\"result\":1}\nhello\n",
        ] {
            assert_eq!(
                results(bad, 2).expect_err(bad).exit_code(),
                2,
                "must be a tool error: {bad}"
            );
        }
    }

    #[test]
    fn a_path_written_twice_is_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_file(dir.path(), "a/b", b"1", false).expect("first write");
        assert!(write_file(dir.path(), "a/b", b"2", false).is_err());
    }
}
