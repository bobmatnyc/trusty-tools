//! How each run of a timed script ended, and its stderr (#13847).
//!
//! Why: the poller starts the timed scripts and never waits for them, and in
//! `poll --once` it ends before most of them do. A script that started and
//! then failed (its file is missing, for one) left no trace.
//! What: [`recorded`] wraps the script's argv in a `/bin/sh` line that stays
//! the script's parent, so the result does not need the poller alive. When
//! the script ends, the wrapper writes `<run id> <exit code>` to
//! `<inbox>/script-runs/<script>.status`, and then the last [`STDERR_KEEP`]
//! bytes of stderr to `<script>.stderr` (mode 0600, replaced whole) unless
//! the run exited 0 with an empty stderr. Each later cycle reads the status
//! ([`read_status`]) and [`RunLog`] counts, per script:
//!
//! - failed runs: a non-zero exit adds one and only a good run clears them.
//!   [`EXIT_ALERT_AFTER`] in a row are the `exit:<script>` alert.
//! - starts with no result: an unreadable, missing or old status is never a
//!   good run. [`SILENT_ALERT_AFTER`] in a row are `silent:<script>`.
//! - selftest starts that left `selftest-state.json` as it was:
//!   [`SELFTEST_STALE_AFTER`] in a row are `stale:runtime selftest`.
//!
//! Alert bound for a script that fails at once, on a 60 s poll: the third
//! failed run starts two periods after the first and the next cycle reads it,
//! so 180 s for the 60 s scripts and 660 s for the 300 s ones. Three, as for
//! a failed start (#13834): one or two failures are a locked database or a
//! network error that the next run repairs.
//! Test: `tests/script_exits_13847.rs`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Failed runs in a row that raise a script's alert; see the module docs.
const EXIT_ALERT_AFTER: u32 = 3;
/// Starts in a row with no result at all that raise the alert: 10 min of a
/// 60 s script. Runs may overlap, so a slow script can have a few open.
const SILENT_ALERT_AFTER: u32 = 10;
/// Selftest starts in a row, 300 s apart, that left its state file unchanged
/// when the alert is raised. The file is then four periods (1200 s) old: a
/// healthy run has one start open, and one slowed by its own 120 s and 180 s
/// child timeouts has two or three.
const SELFTEST_STALE_AFTER: u32 = 4;
/// Bytes of stderr kept per script.
const STDERR_KEEP: &str = "65536";
/// The selftest's name on the clocks.
pub(super) const SELFTEST: &str = "runtime selftest";

/// The wrapper: `$1` is the run id, `$2` the path without its suffix, the rest
/// is the script's argv.
///
/// The status is written before stderr reaches its end, so a process the
/// script left behind cannot hold the result back. `tail` bounds memory and
/// disk. The umask holds in the subshells only: the script keeps the poller's.
/// Both files are renamed into place, as two runs of one script may overlap.
const WRAPPER: &str = r#"id=$1 base=$2 keep=$3
shift 3
err=$({
  "$@" 2>&1 >/dev/null
  code=$?
  (umask 077; printf '%s %s\n' "$id" "$code" >"$base.status.$$" &&
    mv -f "$base.status.$$" "$base.status")
  printf '\nexit %s' "$code"
} | tail -c "$keep")
[ "$err" = "
exit 0" ] && exit 0
(umask 077; printf 'run %s\n%s\n' "$id" "$err" >"$base.stderr.$$" &&
  mv -f "$base.stderr.$$" "$base.stderr")
"#;

/// Where one run of a script starts and leaves its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFiles {
    /// Names the run in the status file; the start time.
    pub id: String,
    /// `<inbox>/script-runs/<script>`, without `.status` or `.stderr`.
    pub base: PathBuf,
    /// The run's working directory; `None` keeps the poller's. #13850: the
    /// Rust self-test finds its checkout from it.
    pub cwd: Option<PathBuf>,
}

/// Makes the directory of the run files, for the owner only.
pub(super) fn prepare(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

/// True when `program` names an executable file, looked up as `execvp` does: a
/// name with a slash is a path, and no `PATH` is the system's default one.
/// Test: `real_missing_interpreter_is_still_a_failed_start`.
fn runnable(program: &str) -> bool {
    let is_exec = |p: &Path| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.is_empty() || program.contains('/') {
        return is_exec(Path::new(program));
    }
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    std::env::split_paths(&path).any(|dir| is_exec(&dir.join(program)))
}

/// `argv` inside [`WRAPPER`].
///
/// # Errors
/// `NotFound` when `argv`'s program is not an executable file: the shell
/// would start in its place and hide the failed start (#13834).
pub(super) fn recorded(argv: &[String], files: &RunFiles) -> io::Result<Vec<String>> {
    let program = argv.first().map(String::as_str).unwrap_or_default();
    if !runnable(program) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{program}: no such executable"),
        ));
    }
    let mut out: Vec<String> = ["/bin/sh", "-c", WRAPPER, "sh", &files.id]
        .map(str::to_owned)
        .to_vec();
    out.push(files.base.to_string_lossy().into_owned());
    out.push(STDERR_KEEP.to_owned());
    out.extend_from_slice(argv);
    Ok(out)
}

/// The run id and exit code in `<base>.status`; `None` when no run has ended.
///
/// # Errors
/// What is wrong with a file that cannot be read or parsed.
pub(super) fn read_status(base: &Path) -> Result<Option<(String, i32)>, String> {
    let text = match fs::read_to_string(base.with_extension("status")) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let parsed = text.trim_end().split_once(' ').and_then(|(id, code)| {
        let code = code.parse().ok()?;
        (!id.is_empty()).then(|| (id.to_owned(), code))
    });
    parsed
        .map(Some)
        .ok_or_else(|| "not a run status".to_owned())
}

/// The `ts` of a whole `selftest-state.json`, as its JSON text; `None` for a
/// missing, unreadable or malformed one, which is never a fresh one.
pub(super) fn selftest_stamp(file: &Path) -> Option<String> {
    let state: Value = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    state.get("failures")?.as_array()?;
    state
        .get("ts")
        .filter(|ts| ts.is_number())
        .map(Value::to_string)
}

/// One script's runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Runs {
    /// The id of the last result counted.
    seen: String,
    /// Failed runs in a row.
    failed: u32,
    /// The last non-zero exit code.
    code: i32,
    /// Starts since the last result.
    open: u32,
}

/// What is known of the timed scripts' runs; kept in the clock file (#12301).
///
/// An older binary ignores this field and drops it at its next save, and the
/// Python poller never reads the file; the counts then start again at zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct RunLog {
    scripts: BTreeMap<String, Runs>,
    /// The selftest state's last stamp.
    selftest_stamp: String,
    /// Selftest starts since that stamp changed.
    selftest_starts: u32,
}

impl RunLog {
    /// Counts the run `id` of `name` that ended with `code`; `good` says
    /// whether that code is a good run. False when it was already counted.
    pub(super) fn ended(&mut self, name: &str, id: &str, code: i32, good: bool) -> bool {
        let runs = self.scripts.entry(name.to_owned()).or_default();
        if runs.seen == id {
            return false;
        }
        runs.seen = id.to_owned();
        runs.open = 0;
        if good {
            runs.failed = 0;
        } else {
            runs.failed = runs.failed.saturating_add(1);
            runs.code = code;
        }
        true
    }

    /// Counts one start of `name`.
    pub(super) fn started(&mut self, name: &str) {
        let runs = self.scripts.entry(name.to_owned()).or_default();
        runs.open = runs.open.saturating_add(1);
        if name == SELFTEST {
            self.selftest_starts = self.selftest_starts.saturating_add(1);
        }
    }

    /// A new stamp in the selftest's state is a fresh result.
    pub(super) fn selftest_wrote(&mut self, stamp: Option<String>) {
        if let Some(stamp) = stamp.filter(|s| *s != self.selftest_stamp) {
            self.selftest_stamp = stamp;
            self.selftest_starts = 0;
        }
    }

    /// Clears the counts of `name`, which is switched off; its last result
    /// stays known, so switching it on does not count that one again.
    pub(super) fn forget(&mut self, name: &str) {
        if let Some(runs) = self.scripts.get_mut(name) {
            (runs.failed, runs.open) = (0, 0);
        }
        if name == SELFTEST {
            self.selftest_starts = 0;
        }
    }

    /// The fingerprint and detail of each open alert, at most one per script.
    /// The detail names the stderr file and never quotes it: it may hold
    /// message text or secrets.
    pub(super) fn faults(&self, stem: impl Fn(&str) -> String) -> Vec<(String, String)> {
        let file = |name: &str| format!("script-runs/{}.stderr in the inbox", stem(name));
        let mut out = Vec::new();
        for (name, runs) in &self.scripts {
            let stderr = file(name);
            if runs.failed >= EXIT_ALERT_AFTER {
                let detail = format!(
                    "{name} exited non-zero three times in a row, last with {}; its stderr is \
                     {stderr}",
                    runs.code
                );
                out.push((format!("exit:{name}"), detail));
            } else if name == SELFTEST && self.selftest_starts >= SELFTEST_STALE_AFTER {
                let detail = format!(
                    "selftest-state.json is unchanged or unreadable after four starts of the \
                     {name}, 300 s apart, so its checks are not known; its stderr is {stderr}"
                );
                out.push((format!("stale:{name}"), detail));
            } else if runs.open >= SILENT_ALERT_AFTER {
                let detail = format!(
                    "{name} reported no exit status for ten starts in a row: it hangs, or \
                     script-runs/{}.status in the inbox cannot be written or read; see poll.log",
                    stem(name)
                );
                out.push((format!("silent:{name}"), detail));
            }
        }
        out
    }
}
