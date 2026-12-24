//! Recording one script run on a sandbox copy of its inputs.
//!
//! Why: #12026 AC1. A slice gate needs the script's whole observable
//! contract, captured without touching live state and without letting the
//! parent's environment (tokens, paths) into the recording.
//! What: [`record`] seeds a [`Sandbox`], runs the program under a cleared
//! environment holding only the allowlist, and builds a [`Recording`] that is
//! scrubbed and [`check`]ed before it is returned. A `.py` program runs under
//! [`PROBE`], a Python audit hook that logs every `open` and directory
//! listing (an `os.open` write flag counts as a write, not a read), so
//! `reads` names the input files the script used and an open outside the
//! sandbox (live state) is refused. A missing probe log is an error.
//! With [`RecordSpec::clock`] set, the probe first runs [`CLOCK_PY`], which
//! freezes the script's wall clock at that instant, and `TZ` defaults to
//! `UTC` in the recorded env (#12028). A `.sh` program's directory is
//! scrubbed as `{PROG}`, as a `.py` script's is (#12030 P3a).
//! Test: `record_captures_argv_stdin_env_files_and_writes`,
//! `record_keeps_env_outside_the_allowlist_out`,
//! `record_refuses_a_read_outside_the_sandbox`,
//! `record_counts_an_os_open_write_as_a_write_not_a_read`,
//! `record_refuses_a_run_whose_probe_log_is_missing`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::fakes::{FakeAnswer, FakeDir, Fakes};
use super::sandbox::{Sandbox, Snapshot, changes, rel_key};
use super::{CLOCK_ENV, ROOT_TOKEN, Recording, ReplayError, Scrubber, check};

/// The most seed bytes one recording copies; a fixture is text, not a tree.
const SEED_LIMIT: u64 = 16 * 1024 * 1024;

/// The open probe. It drops its own variable before the script runs, so the
/// script's environment is the allowlist alone.
const PROBE: &str = r#"import os, runpy, sys
_log = open(os.environ.pop("TRUSTY_REPLAY_PROBE"), "a", encoding="utf-8")
_clock = os.environ.pop("TRUSTY_REPLAY_CLOCK", None)
if _clock is not None:
    _ns = {}
    _src = os.path.join(os.path.dirname(os.path.abspath(__file__)), "clock.py")
    with open(_src, encoding="utf-8") as _f:
        exec(compile(_f.read(), _src, "exec"), _ns)
    _ns["freeze"](_clock)
_log.write("probe\tstart\n")
_W = os.O_WRONLY | os.O_RDWR | os.O_APPEND | os.O_CREAT | os.O_TRUNC
for _p in sys.path[1:]:
    _log.write("path\t" + os.path.abspath(_p) + "\n")
def _hook(ev, args):
    if ev == "open" and isinstance(args[0], (str, bytes)):
        if isinstance(args[1], str):
            mode = args[1]
        else:
            mode = "w" if isinstance(args[2], int) and args[2] & _W else "r"
        _log.write(mode + "\t" + os.path.abspath(os.fsdecode(args[0])) + "\n")
    elif ev in ("os.listdir", "os.scandir") and isinstance(args[0], (str, bytes, type(None))):
        _log.write("list\t" + os.path.abspath(os.fsdecode(args[0] or ".")) + "\n")
    else:
        return
    _log.flush()
sys.addaudithook(_hook)
_script = os.path.abspath(sys.argv[1])
sys.argv = sys.argv[1:]
sys.path[0] = os.path.dirname(_script); sys.excepthook = sys.__excepthook__  # #13841: no host crash hook; same line keeps traceback line numbers
runpy.run_path(_script, run_name="__main__")
"#;

/// The clock wrapper the probe loads when [`CLOCK_ENV`] is set (#12028). It
/// patches the time functions; the script runs unmodified.
const CLOCK_PY: &str = include_str!("clock.py");

/// One allowlist entry: a fixed value (may hold `{ROOT}`) or the parent's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvRule {
    /// `NAME=VALUE`.
    Set(String, String),
    /// `NAME`: the parent's value, when it has one.
    Pass(String),
}

/// What to record.
#[derive(Debug, Clone)]
pub struct RecordSpec {
    /// The script or binary.
    pub program: PathBuf,
    /// Arguments after the program; `{ROOT}` is the sandbox root.
    pub argv: Vec<String>,
    /// Bytes for stdin.
    pub stdin: String,
    /// The environment allowlist.
    pub env: Vec<EnvRule>,
    /// Live files or directories copied in first: `(source, relative dest)`.
    pub seeds: Vec<(PathBuf, String)>,
    /// Fleet session names to scrub and refuse.
    pub sessions: Vec<String>,
    /// The run's deadline.
    pub timeout: Duration,
    /// Fake executables by name; empty records without fakes (#12028).
    pub fakes: BTreeMap<String, Vec<FakeAnswer>>,
    /// The frozen instant, epoch seconds; `None` runs on the live clock (#12028).
    pub clock: Option<i64>,
}

/// The Python probe for a `.py` program: the interpreter, its arguments and
/// the directory holding the probe and its log (removed on drop).
pub(super) struct Python {
    pub(super) interpreter: PathBuf,
    pub(super) prefix: Vec<String>,
    pub(super) dir: Sandbox,
    pub(super) log: PathBuf,
}

impl Python {
    /// `Some` when `program` is a `.py` script.
    pub(super) fn for_program(
        program: &Path,
        parent_env: &BTreeMap<String, String>,
    ) -> Result<Option<Self>, ReplayError> {
        if program.extension().and_then(|e| e.to_str()) != Some("py") {
            return Ok(None);
        }
        let interpreter = parent_env
            .get("PATH")
            .into_iter()
            .flat_map(|p| p.split(':'))
            .map(|d| Path::new(d).join("python3"))
            .find(|p| p.is_file())
            .ok_or(ReplayError::NoPython)?;
        let dir = Sandbox::new("probe")?;
        let probe = dir.root().join("probe.py");
        for (name, text) in [("probe.py", PROBE), ("clock.py", CLOCK_PY)] {
            std::fs::write(dir.root().join(name), text).map_err(|source| ReplayError::Io {
                what: format!("write {name}"),
                source,
            })?;
        }
        let script = std::path::absolute(program).map_err(|source| ReplayError::Io {
            what: "resolve script".into(),
            source,
        })?;
        let prefix = vec![
            "-B".into(),
            probe.to_string_lossy().into_owned(),
            script.to_string_lossy().into_owned(),
        ];
        let log = dir.root().join("probe.log");
        Ok(Some(Self {
            interpreter,
            prefix,
            dir,
            log,
        }))
    }
}

/// The scrubber for a run in `sb` of `program`, with the probe dir if any.
/// Test: `record_scrubs_a_shell_scripts_own_directory`.
pub(super) fn run_scrubber(
    sb: &Sandbox,
    program: &Path,
    python: Option<&Python>,
    fakes: Option<&FakeDir>,
    parent_env: &BTreeMap<String, String>,
) -> Scrubber {
    let mut s = Scrubber::new().path(sb.root(), ROOT_TOKEN);
    if let Some(f) = fakes {
        s = s.path(f.root(), "{FAKES}"); // See #12028
    }
    // A script's own directory shows only in its tracebacks and, for a `.sh`
    // script, in bash's error lines (#12030 P3a); a binary's directory
    // (`/bin`) would also match `PATH` text, so it is left alone.
    let shell = program.extension().is_some_and(|e| e == "sh");
    if let Some(py) = python {
        s = s.path(py.dir.root(), "{PROBE}");
    }
    if (python.is_some() || shell)
        && let Some(dir) = std::path::absolute(program)
            .ok()
            .as_deref()
            .and_then(Path::parent)
    {
        s = s.path(dir, "{PROG}");
    }
    home_rules(s, parent_env)
}

/// `s` plus the parent's `HOME`, and `/Users/<name>` and `/home/<name>` for
/// its last component (the same owner on a macOS or a Linux host), as `{HOME}`.
fn home_rules(mut s: Scrubber, parent_env: &BTreeMap<String, String>) -> Scrubber {
    let Some(home) = parent_env.get("HOME").map(Path::new) else {
        return s;
    };
    if let Some(name) = home.file_name().and_then(|n| n.to_str()) {
        for base in ["/Users", "/home"] {
            s = s.path(&Path::new(base).join(name), "{HOME}");
        }
    }
    s.path(home, "{HOME}")
}

fn text(bytes: Vec<u8>, field: &str) -> Result<String, ReplayError> {
    String::from_utf8(bytes).map_err(|_| ReplayError::NotUtf8(field.to_owned()))
}

/// Records `spec`, reading pass-through values from `parent_env`.
///
/// Why: see the module doc; `parent_env` is a parameter so a test can prove
/// a variable outside the allowlist never arrives.
/// What: refuse an env rule for `HOME` or `PATH`, and a clock on a program
/// that is not a `.py` script (#12028), then seed, run,
/// diff the sandbox, scrub, [`check`]. With a clock, `TZ=UTC` joins the env
/// unless a rule names `TZ`, and the program gets [`CLOCK_ENV`]. Returns the
/// scrubbed recording; nothing is written.
/// Test: `record_captures_argv_stdin_env_files_and_writes`,
/// `record_keeps_env_outside_the_allowlist_out`,
/// `a_recorded_path_env_cannot_displace_the_fake_stubs`,
/// `a_clocked_script_replays_clean_against_a_stand_in_that_reads_the_seam`,
/// `clock_on_a_program_the_wrapper_cannot_freeze_is_refused`.
pub fn record(
    spec: &RecordSpec,
    parent_env: &BTreeMap<String, String>,
) -> Result<Recording, ReplayError> {
    // See #12028: the sandbox owns HOME and PATH; a recorded value would
    // claim an environment the program never saw.
    if let Some(k) = spec
        .env
        .iter()
        .map(|r| match r {
            EnvRule::Set(k, _) | EnvRule::Pass(k) => k,
        })
        .find(|k| *k == "HOME" || *k == "PATH")
    {
        return Err(ReplayError::BadArg(format!(
            "--env {k}: the sandbox sets HOME and PATH itself"
        )));
    }
    // See #12028: only the `.py` probe freezes the clock; a recording must
    // not claim an instant the program never ran at.
    if spec.clock.is_some() && spec.program.extension().and_then(|e| e.to_str()) != Some("py") {
        return Err(ReplayError::BadArg(format!(
            "--clock: {} is not a .py script, so its clock cannot be frozen",
            spec.program.display()
        )));
    }
    // Inputs are scrubbed before the run, so the program sees exactly what is
    // recorded and a replay of the recorded inputs is faithful by construction.
    let input = home_rules(Scrubber::new(), parent_env).sessions(&spec.sessions);
    let sb = Sandbox::new("rec")?;
    let mut budget = SEED_LIMIT;
    for (src, rel) in &spec.seeds {
        sb.seed(src, rel, &mut budget)?;
    }
    for (rel, bytes) in sb.snapshot()? {
        sb.put(
            &rel,
            &input.text(&text(bytes, &format!("input file {rel}"))?),
        )?;
    }
    let before = sb.snapshot()?;
    let mut env = BTreeMap::new();
    for rule in &spec.env {
        let (k, v) = match rule {
            EnvRule::Set(k, v) => (k, Some(v)),
            EnvRule::Pass(k) => (k, parent_env.get(k)),
        };
        if let Some(v) = v {
            env.insert(k.clone(), input.text(v));
        }
    }
    if spec.clock.is_some() {
        // See #12028: pin the zone too, so local time is the same on every host.
        env.entry("TZ".to_owned())
            .or_insert_with(|| "UTC".to_owned());
    }
    let argv: Vec<String> = spec.argv.iter().map(|a| input.text(a)).collect();
    let stdin = input.text(&spec.stdin);
    let python = Python::for_program(&spec.program, parent_env)?;
    // See #12028: the stubs answer the scrubbed inputs the recording keeps.
    let stubs = Fakes {
        stubs: spec.fakes.clone(),
        calls: Vec::new(),
    }
    .map(|t| input.text(t))
    .stubs;
    let fake_dir = if stubs.is_empty() {
        None
    } else {
        Some(FakeDir::new(&stubs, &|t| sb.expand(t))?)
    };
    let mut run_env = env.clone();
    if let Some(t) = spec.clock {
        run_env.insert(CLOCK_ENV.into(), t.to_string()); // See #12028
    }
    let (program, prefix) = match &python {
        Some(py) => {
            let log = py.log.to_string_lossy().into_owned();
            run_env.insert("TRUSTY_REPLAY_PROBE".into(), log);
            (py.interpreter.clone(), py.prefix.clone())
        }
        None => (spec.program.clone(), Vec::new()),
    };
    let bin = fake_dir.as_ref().map(FakeDir::bin);
    let fin = sb.run(
        &program,
        &prefix,
        &argv,
        &run_env,
        &stdin,
        spec.timeout,
        bin,
    )?;
    let exit = fin.status.code().ok_or(ReplayError::Signal)?;
    let after = sb.snapshot()?;
    let reads = match &python {
        Some(py) => Some(probe_reads(
            py,
            &spec.program,
            sb.root(),
            &before,
            parent_env,
        )?),
        None => None,
    };
    let mut files = BTreeMap::new();
    for (k, v) in before.clone() {
        files.insert(k.clone(), text(v, &format!("input file {k}"))?);
    }
    let mut writes = BTreeMap::new();
    for (k, v) in changes(&before, &after) {
        let content = v
            .map(|b| text(b, &format!("written file {k}")))
            .transpose()?;
        writes.insert(k, content);
    }
    let fakes = match &fake_dir {
        None => None,
        Some(dir) => {
            let calls = dir.calls()?;
            let names = calls.iter().filter_map(|c| c.first());
            if let Some(name) = names.into_iter().find(|n| !stubs.contains_key(*n)) {
                return Err(ReplayError::Undeclared(name.clone()));
            }
            Some(Fakes { stubs, calls })
        }
    };
    let mut raw = Recording {
        version: 0,
        argv,
        stdin,
        env,
        files,
        reads,
        stdout: text(fin.stdout, "stdout")?,
        stderr: text(fin.stderr, "stderr")?,
        exit,
        writes,
        fakes,
        clock: spec.clock,
    };
    raw.version = raw.expected_version();
    let scrubber = run_scrubber(
        &sb,
        &spec.program,
        python.as_ref(),
        fake_dir.as_ref(),
        parent_env,
    )
    .sessions(&spec.sessions);
    let rec = scrubber.recording(raw);
    check(&rec, &spec.sessions)?;
    Ok(rec)
}

/// `path` with every symlink resolved; `what` names the step in the error.
fn canonical(path: &Path, what: &str) -> Result<PathBuf, ReplayError> {
    std::fs::canonicalize(path).map_err(|source| ReplayError::Io {
        what: what.into(),
        source,
    })
}

/// Why: a missing file (a `__pycache__` lookup) cannot be canonicalized, and
/// its raw form under a symlinked dir (macOS `/tmp` -> `/private/tmp`) never
/// matches the canonical sandbox or script dir (#12471).
/// What: `raw` canonicalized; when it does not exist, its nearest existing
/// ancestor canonicalized with the missing components joined back; else
/// `raw` unchanged (a raw prefix can only fail to match: counted outside).
/// Test: `probe_counts_a_missing_lookup_under_a_symlinked_dir_as_inside`,
/// `probe_still_refuses_a_missing_lookup_outside_the_sandbox`.
fn resolve(raw: &str) -> PathBuf {
    let raw = Path::new(raw);
    let mut tail = Vec::new();
    let mut cur = raw;
    loop {
        if let Ok(base) = std::fs::canonicalize(cur) {
            return tail.iter().rev().fold(base, |b, n| b.join(n));
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                cur = parent;
            }
            _ => return raw.to_path_buf(),
        }
    }
}

/// The sandbox input files the probe saw opened or listed; an error when the
/// script reached a file outside the sandbox that is not its own code.
///
/// Why: `reads` must name every input the script used, and an outside open
/// (live state) must be refused.
/// What: canonicalizes each logged path and compares it with the canonical
/// sandbox root, script dir and `sys.path` entries ([`resolve`]).
/// Test: `record_refuses_a_read_outside_the_sandbox`,
/// `record_resolves_a_script_dir_reached_through_a_symlink`,
/// `record_refuses_a_python_script_whose_dir_does_not_resolve`,
/// `probe_counts_a_missing_lookup_under_a_symlinked_dir_as_inside`.
fn probe_reads(
    py: &Python,
    program: &Path,
    root: &Path,
    before: &Snapshot,
    parent_env: &BTreeMap<String, String>,
) -> Result<Vec<String>, ReplayError> {
    // #12026: no log, or one without the probe's first line, means the reads
    // are unknown; an empty list would pass an outside read silently.
    let log = std::fs::read_to_string(&py.log)
        .ok()
        .filter(|l| l.starts_with("probe\tstart\n"))
        .ok_or(ReplayError::ProbeLog)?;
    // #12026: each opened path is canonicalized below, so the prefixes it is
    // compared with must be canonical too (macOS `/var` -> `/private/var`);
    // an unresolvable root or script dir is an error, never "inside".
    let root = canonical(root, "canonicalize sandbox root")?;
    let script_dir = std::path::absolute(program)
        .ok()
        .as_deref()
        .and_then(Path::parent)
        .map(|d| canonical(d, "canonicalize script dir"))
        .transpose()?;
    let root = root.as_path();
    // A `sys.path` entry that does not exist (a `.zip`) keeps its raw form;
    // a raw prefix can only fail to match, which counts a read as external.
    let lib: Vec<PathBuf> = log
        .lines()
        .filter_map(|l| l.strip_prefix("path\t"))
        .map(resolve)
        .collect();
    let mut reads = BTreeSet::new();
    let mut external = Vec::new();
    for (kind, raw) in log.lines().filter_map(|l| l.split_once('\t')) {
        if kind == "path" || kind == "probe" {
            continue;
        }
        let p = resolve(raw);
        let write = kind.contains(['w', 'a', 'x', '+']);
        if p.starts_with(root) {
            let rel = rel_key(root, &p);
            if kind == "list" {
                let inside = |k: &&String| match k.rsplit_once('/') {
                    Some((dir, _)) => dir == rel,
                    None => rel.is_empty(),
                };
                reads.extend(before.keys().filter(inside).cloned());
            } else if !write && before.contains_key(&rel) {
                reads.insert(rel);
            }
            continue;
        }
        let own_code = script_dir.as_deref().is_some_and(|d| p.starts_with(d))
            && (kind == "list"
                || p.components().any(|c| c.as_os_str() == "__pycache__")
                || p.extension()
                    .is_some_and(|e| e == "py" || e == "pyc" || e == "so"));
        let library = !write && lib.iter().any(|l| p.starts_with(l));
        if !(own_code || library || p.starts_with("/dev")) {
            external.push(p);
        }
    }
    if let Some(first) = external.first() {
        let home = parent_env.get("HOME").map(PathBuf::from);
        let shown = match home.as_deref().and_then(|h| first.strip_prefix(h).ok()) {
            Some(rest) => format!("~/{}", rest.display()),
            None => first.display().to_string(),
        };
        return Err(ReplayError::External {
            count: external.len(),
            first: shown,
        });
    }
    Ok(reads.into_iter().collect())
}

// #12471: probe tests for symlinked script and sandbox paths.
#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
