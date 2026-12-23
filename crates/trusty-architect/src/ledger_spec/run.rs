//! The Python side of the `ledger_spec_check` port: the unittest loader and
//! the test runs, in one child `python3` (#12298).
//!
//! Why: owner ruling Q3 keeps the guards Python; the port owns the checks.
//! Python's loader also yields `test_` methods a class inherits from a base
//! imported from another module (and the imported base's own tests), which a
//! scan of one file cannot see, so the names come from the loader itself.
//! What: [`Session::load`] starts [`HELPER`], which loads the module the way
//! the script does and sends the flattened test names. [`Session::finish`]
//! sends the groups of test indices the port built, one per invariant in id
//! order; the child runs each group as one `TestSuite` with a fresh
//! `TestResult`, in the same process, and sends back each group's failure
//! then error tracebacks plus every byte the tests and the import wrote to
//! stdout. The child's fd 1 is a temp file for that capture; the protocol
//! runs on a copy of the original fd 1.
//! Test: `ledger_spec_golden_replays_against_the_port` (tests/ledger_spec_parity.rs).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread::JoinHandle;

use serde_json::Value;

use super::LedgerSpecError;

/// The child program: argv is `<scripts dir> <module>`; stdin carries the groups.
///
/// `sys.path` gets the scripts dir twice at the front, as the script's own
/// run has it (its directory, then its `sys.path.insert`); once under
/// `PYTHONSAFEPATH`, which keeps a script's directory off the path.
pub const HELPER: &str = r#"import json, os, sys, tempfile, unittest
proto = os.fdopen(os.dup(1), "w", encoding="utf-8")
cap = tempfile.TemporaryFile()
os.dup2(cap.fileno(), 1)
scripts, module = sys.argv[1], sys.argv[2]
sys.argv = [os.path.join(scripts, "ledger_spec_check.py")]
if not getattr(sys.flags, "safe_path", False):
    sys.path[0] = scripts
sys.path.insert(0, scripts)


def captured():
    sys.stdout.flush()
    cap.seek(0)
    return cap.read().decode("latin-1")


def send(obj):
    proto.write(json.dumps(obj) + "\n")
    proto.flush()


def flat(suite):
    for t in suite:
        if isinstance(t, unittest.TestSuite):
            yield from flat(t)
        else:
            yield t


try:
    tests = list(flat(unittest.defaultTestLoader.loadTestsFromName(module)))
    send({"names": [t._testMethodName for t in tests]})
    groups = json.loads(sys.stdin.readline())
    results = []
    for g in groups:
        res = unittest.TestResult()
        unittest.TestSuite([tests[i] for i in g]).run(res)
        results.append([tb for _, tb in res.failures + res.errors])
except BaseException:
    send({"crash": captured()})
    raise
send({"results": results, "stdout": captured()})
"#;

/// What [`Session::load`] needs.
pub struct Runner<'a> {
    /// The directory put first on `sys.path` (the script's `scripts/`).
    pub scripts_dir: &'a Path,
    /// The module name `loadTestsFromName` gets.
    pub module: &'a str,
    /// The child's whole environment; its `PATH` finds `python3`.
    pub env: &'a [(String, String)],
}

/// The first executable `python3` on the `PATH` in `env` (an empty entry is `.`).
fn python3(env: &[(String, String)]) -> Option<PathBuf> {
    let path = env.iter().rev().find(|(k, _)| k == "PATH")?;
    path.1.split(':').find_map(|dir| {
        let p = Path::new(if dir.is_empty() { "." } else { dir }).join("python3");
        is_executable(&p).then_some(p)
    })
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

/// A child that has sent its test names and waits for the groups.
pub struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    /// The loader's tests, flattened, by `_testMethodName`, in loader order.
    pub names: Vec<String>,
}

/// What the child sent back for the groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    /// Per group, the failure tracebacks then the error tracebacks.
    pub results: Vec<Vec<String>>,
    /// Every byte the import and the tests wrote to stdout.
    pub stdout: Vec<u8>,
    /// The child's stderr.
    pub stderr: Vec<u8>,
}

/// One protocol message: `{"names"}`, `{"results", "stdout"}` or `{"crash"}`.
enum Message {
    Body(Value),
    Crash(Vec<u8>),
}

/// A latin-1 JSON string back to its bytes.
fn latin1(v: &Value) -> Result<Vec<u8>, LedgerSpecError> {
    let s = v
        .as_str()
        .ok_or_else(|| LedgerSpecError::Protocol("captured stdout is not a string".into()))?;
    s.chars()
        .map(|c| {
            u8::try_from(u32::from(c))
                .map_err(|_| LedgerSpecError::Protocol("captured stdout is not latin-1".into()))
        })
        .collect()
}

impl Session {
    /// Why: the test names are the right side of every check.
    /// What: spawns the child and reads its first message.
    /// Test: `ledger_spec_golden_replays_against_the_port`.
    pub fn load(cx: &Runner) -> Result<Self, LedgerSpecError> {
        let python = python3(cx.env).ok_or(LedgerSpecError::NoPython)?;
        let spawn_err = |e: std::io::Error| LedgerSpecError::Spawn {
            program: python.clone(),
            msg: e.to_string(),
        };
        let mut child = Command::new(&python)
            .arg("-c")
            .arg(HELPER)
            .arg(cx.scripts_dir)
            .arg(cx.module)
            .env_clear()
            .envs(cx.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(spawn_err)?;
        // A thread drains stderr so a test that writes a lot cannot block the child.
        let stderr = child.stderr.take().map(|mut s| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                // A read error ends the capture; what was read is kept.
                let _ = s.read_to_end(&mut buf);
                buf
            })
        });
        let stdin = child.stdin.take();
        let Some(stdout) = child.stdout.take() else {
            return Err(LedgerSpecError::Protocol("no child stdout".into()));
        };
        let mut session = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr,
            names: Vec::new(),
        };
        match session.read()? {
            Message::Crash(out) => Err(session.crashed(out)),
            Message::Body(v) => {
                let names = v["names"]
                    .as_array()
                    .ok_or_else(|| LedgerSpecError::Protocol("no names".into()))?
                    .iter()
                    .map(|n| n.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| LedgerSpecError::Protocol("a name is not a string".into()))?;
                session.names = names;
                Ok(session)
            }
        }
    }

    /// Why: each invariant's tests run as one suite, in the loader's process.
    /// What: sends `groups` (indices into [`Session::names`]) and returns the
    /// child's results; a child that raised is [`LedgerSpecError::Crashed`].
    /// Test: `ledger_spec_golden_replays_against_the_port`.
    pub fn finish(mut self, groups: &[Vec<usize>]) -> Result<Finished, LedgerSpecError> {
        let line =
            serde_json::to_string(groups).map_err(|e| LedgerSpecError::Protocol(e.to_string()))?;
        if let Some(mut stdin) = self.stdin.take() {
            // A child that already died closed the pipe; its message says why.
            let _ = stdin.write_all(format!("{line}\n").as_bytes());
        }
        match self.read()? {
            Message::Crash(out) => Err(self.crashed(out)),
            Message::Body(v) => {
                let results = v["results"]
                    .as_array()
                    .ok_or_else(|| LedgerSpecError::Protocol("no results".into()))?
                    .iter()
                    .map(|g| {
                        g.as_array()?
                            .iter()
                            .map(|tb| tb.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>()
                    })
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| LedgerSpecError::Protocol("bad results".into()))?;
                let stdout = latin1(&v["stdout"])?;
                let (_, stderr) = self.wait();
                Ok(Finished {
                    results,
                    stdout,
                    stderr,
                })
            }
        }
    }

    /// Reads one protocol line; end of stream is a protocol failure.
    fn read(&mut self) -> Result<Message, LedgerSpecError> {
        let mut line = String::new();
        let n = self
            .stdout
            .read_line(&mut line)
            .map_err(|e| LedgerSpecError::Protocol(e.to_string()))?;
        if n == 0 {
            let (code, stderr) = self.wait();
            return Err(LedgerSpecError::Crashed {
                code,
                stdout: Vec::new(),
                stderr,
            });
        }
        let v: Value =
            serde_json::from_str(&line).map_err(|e| LedgerSpecError::Protocol(e.to_string()))?;
        if v.get("crash").is_some() {
            return Ok(Message::Crash(latin1(&v["crash"])?));
        }
        Ok(Message::Body(v))
    }

    /// The child's exit code (1 when killed by a signal) and its stderr.
    fn wait(&mut self) -> (i32, Vec<u8>) {
        drop(self.stdin.take());
        let code = self.child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
        let stderr = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        (code, stderr)
    }

    /// A child that raised: its exit code, the stdout it captured, its stderr.
    fn crashed(&mut self, stdout: Vec<u8>) -> LedgerSpecError {
        let (code, stderr) = self.wait();
        LedgerSpecError::Crashed {
            code,
            stdout,
            stderr,
        }
    }
}
