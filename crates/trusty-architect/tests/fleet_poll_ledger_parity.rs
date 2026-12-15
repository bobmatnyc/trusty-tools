//! #12301: the `fleet-poll-ledger` port replays the golden recorded from the frozen script.
//!
//! Why: the script's contract is its stdout object, one stderr line per failed
//! step, its exit code and the files a shadow run writes; the port must keep
//! every one; #12301 wire-3 runs it in the cycle (Dt7 retired Decision F2).
//! What: `tests/fixtures/fleet_poll_ledger/gen.py` ran the frozen
//! `fleet-poll-ledger.py` from the Architect scripts at freeze
//! `a0c198320b5f20b01194ef8771a703a51ccd77e0` (2026-12-07; the script's last
//! commit is `ec0dd39e6c`, 2026-11-19) against a STUB `fleet-poll.py`: it
//! copies `LOG`, `STATE`, `clean`, `iso` and `log` from the frozen
//! `fleet-poll.py` (CHANGING, last commit `0d0d97f57a`, 2026-12-07) and gives
//! the ten steps, `list_panes` and `run_dashboard_updates` their frozen
//! signatures with SYNTHETIC bodies driven by each case's spec. [`Stub`] here
//! is the same stub behind the port's `FleetPoll` seam: it returns the spec's
//! alerts, logs its lines, sets or drops state keys, raises its exception, and
//! appends each call to `calls.jsonl`. Compared per case: stdout bytes, stderr
//! (a crash as its last traceback line), exit code, and every file the run
//! left (a `.log` file without its timestamps, `calls.jsonl` parsed). The temp
//! dir is `{tmp}`. No `python3` is needed.
//! Test: `fleet_poll_ledger_golden_replays_against_the_port`,
//! `fleet_poll_ledger_golden_records_its_source`,
//! `fleet_poll_ledger_is_reached_only_through_the_ledger_cycle`.
#![cfg(unix)]

mod golden_source;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use golden_source::source_problems;
use trusty_architect::il::Json;
use trusty_architect::poller::steps::ledger_run::{
    Alerts, Factory, FleetPoll, Raised, STEPS, main,
};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// Every golden case, in `gen.py` order (#12301).
const CASES: [&str; 27] = [
    "all-ok",
    "one-raises",
    "one-logs-error",
    "several-fail",
    "shadow",
    "shadow-check-raises",
    "shadow-check-empty",
    "shadow-no-check",
    "shadow-stamp-unwritable",
    "shadow-dir-created",
    "shadow-empty-is-live",
    "state-missing",
    "state-not-object",
    "state-bad-json",
    "state-not-utf8",
    "state-is-a-directory",
    "state-python-only-values",
    "state-default-path",
    "state-unchanged-values",
    "state-set-none-when-absent",
    "now-given",
    "now-given-shadow",
    "now-default",
    "log-unwritable",
    "bad-now",
    "unknown-arg",
    "help",
];

/// The frozen blobs the golden must name (`git rev-parse <commit>:scripts/<name>`).
const BLOBS: [(&str, &str); 2] = [
    (
        "fleet-poll-ledger.py",
        "cee7efdabf50051bfadad8c2c7468b63f2a39067",
    ),
    ("fleet-poll.py", "9e51089d7ad7b57ccbba6997c7781d5d8b2ffae2"),
];

/// The `fleet-poll.py` names the stub view carries (objective 4 of #12301).
const STUBBED: [&str; 11] = [
    "il_cron_alerts",
    "share_request_alerts",
    "reminder_alerts",
    "ctx_watch_alerts",
    "run_dashboard_updates",
    "stale_task_alerts",
    "factory_overdue_alerts",
    "morning_brief_alerts",
    "dream_alerts",
    "list_panes",
    "exited_step",
];
const COPIED: [&str; 11] = [
    "HERE",
    "ROOT",
    "INBOX",
    "STATE",
    "LOG",
    "DETAIL_MAX",
    "SECRET",
    "LONG_TOKEN",
    "clean",
    "iso",
    "log",
];

fn golden() -> Result<Json, E> {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fleet_poll_ledger/golden.json");
    Ok(Json::parse(&std::fs::read_to_string(p)?)?)
}

fn text<'a>(v: Option<&'a Json>, what: &str) -> Result<&'a str, E> {
    v.and_then(Json::as_str)
        .ok_or_else(|| format!("golden: {what} is not a string").into())
}

/// Seconds since the epoch.
fn wall() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// The stub `fleet-poll.py` of `gen.py`, as the port's seam.
struct Stub {
    spec: Json,
    log_path: String,
    state_path: String,
    logged: Vec<String>,
}

impl Stub {
    fn step(&self, name: &str) -> Json {
        self.spec
            .get("steps")
            .and_then(|s| s.get(name))
            .cloned()
            .unwrap_or(Json::Obj(Vec::new()))
    }

    /// `_record`: one `calls.jsonl` line; `now` reads `"wall"` when the spec says so.
    fn record(&self, step: &str, kw: Vec<(&str, Json)>) {
        let wall_now = self.spec.get("now_wall").is_some_and(Json::truthy);
        let mut rec = vec![("step".to_owned(), Json::from(step))];
        for (k, v) in kw {
            let v = match v {
                Json::Float(n) if k == "now" && wall_now && (n - wall()).abs() < 600.0 => {
                    Json::from("wall")
                }
                other => other,
            };
            rec.push((k.to_owned(), v));
        }
        let path = self.spec.s("calls").to_owned();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
            .unwrap_or_else(|e| panic!("calls file {path}: {e}"));
        writeln!(f, "{}", Json::Obj(rec).dump()).unwrap_or_else(|e| panic!("calls: {e}"));
    }

    fn raised(spec: &Json) -> Option<Raised> {
        let r = spec.get("raise")?.as_arr()?;
        Some(Raised {
            class: r.first()?.as_str()?.to_owned(),
            message: r.get(1)?.as_str()?.to_owned(),
        })
    }

    /// `_act`: log, change state, raise, else the spec's alerts.
    fn act(&mut self, name: &str, state: Option<&mut Json>) -> Alerts {
        let s = self.step(name);
        for line in s.arr("log") {
            self.logged
                .push(line.as_str().unwrap_or_default().to_owned());
        }
        if let Some(state) = state {
            for (k, v) in s.get("set").map(Json::entries).unwrap_or_default() {
                state.set(k, v.clone());
            }
            for k in s.arr("drop") {
                state.remove(k.as_str().unwrap_or_default());
            }
        }
        match Self::raised(&s) {
            Some(e) => Err(e),
            None => Ok(s.arr("alerts").to_vec()),
        }
    }

    fn plain(&mut self, name: &str, now: f64, dry_run: bool) -> Alerts {
        self.record(
            name,
            vec![("now", Json::Float(now)), ("dry_run", Json::Bool(dry_run))],
        );
        self.act(name, None)
    }

    fn with_state(&mut self, name: &str, state: &mut Json, now: f64) -> Alerts {
        self.record(
            name,
            vec![("now", Json::Float(now)), ("state", state.clone())],
        );
        self.act(name, Some(state))
    }
}

impl FleetPoll for Stub {
    fn il_cron_alerts(&mut self, now: f64, dry_run: bool) -> Alerts {
        self.plain("il_cron", now, dry_run)
    }
    fn share_request_alerts(&mut self, now: f64, dry_run: bool) -> Alerts {
        self.plain("share_request", now, dry_run)
    }
    fn reminder_alerts(&mut self, now: f64, dry_run: bool) -> Alerts {
        self.plain("reminder", now, dry_run)
    }
    fn ctx_watch_alerts(&mut self, now: f64, dry_run: bool) -> Alerts {
        self.plain("ctx_watch", now, dry_run)
    }
    fn run_dashboard_updates(&mut self) -> Result<(), Raised> {
        self.record("run_dashboard_updates", Vec::new());
        self.act("run_dashboard_updates", None).map(|_| ())
    }
    fn stale_task_alerts(&mut self, now: f64) -> Alerts {
        self.record("stale_tasks", vec![("now", Json::Float(now))]);
        self.act("stale_tasks", None)
    }
    fn factory_overdue_alerts(&mut self, now: f64, dry_run: bool) -> Result<Factory, Raised> {
        self.record(
            "factory_overdue",
            vec![("now", Json::Float(now)), ("dry_run", Json::Bool(dry_run))],
        );
        let mut checked = None;
        if let Some(c) = self.step("factory_overdue").get("check").cloned() {
            self.record(
                "factory_tasks.check",
                vec![("now", Json::Float(now)), ("write", Json::Bool(!dry_run))],
            );
            if let Some(e) = Self::raised(&c) {
                self.logged.push(format!("factory tasks ERROR {e}"));
                return Ok(Factory::default());
            }
            checked = Some(c.arr("rows").to_vec());
        }
        let alerts = self.act("factory_overdue", None)?;
        Ok(Factory { alerts, checked })
    }
    fn morning_brief_alerts(&mut self, state: &mut Json, now: f64) -> Alerts {
        self.with_state("morning_brief", state, now)
    }
    fn dream_alerts(&mut self, state: &mut Json, now: f64) -> Alerts {
        self.with_state("dream", state, now)
    }
    fn list_panes(&mut self) -> Result<Json, Raised> {
        self.record("list_panes", Vec::new());
        let p = self
            .spec
            .get("panes")
            .cloned()
            .unwrap_or(Json::Obj(Vec::new()));
        match Self::raised(&p) {
            Some(e) => Err(e),
            None => Ok(Json::Arr(p.arr("rows").to_vec())),
        }
    }
    fn exited_step(&mut self, state: &mut Json, panes: &Json, now: f64, dry_run: bool) -> Alerts {
        self.record(
            "exited_step",
            vec![
                ("now", Json::Float(now)),
                ("dry_run", Json::Bool(dry_run)),
                ("state", state.clone()),
                ("panes", panes.clone()),
            ],
        );
        self.act("exited_step", Some(state))
    }
    fn take_logged(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logged)
    }
    /// The frozen `log`: `"<iso> <msg>"` appended to `LOG`.
    fn log(&mut self, msg: &str) -> Result<(), Raised> {
        let opened = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.log_path);
        let mut f = opened.map_err(|e| {
            let errno = e.raw_os_error().unwrap_or(0);
            let full = e.to_string();
            let strerror = full.split(" (os error").next().unwrap_or(&full).to_owned();
            Raised {
                class: if errno == 2 {
                    "FileNotFoundError"
                } else {
                    "OSError"
                }
                .to_owned(),
                message: format!("[Errno {errno}] {strerror}: '{}'", self.log_path),
            }
        })?;
        writeln!(f, "2026-12-07T00:00:00Z {msg}").map_err(|e| Raised {
            class: "OSError".to_owned(),
            message: e.to_string(),
        })
    }
    fn set_log_path(&mut self, path: &str) {
        self.log_path = path.to_owned();
    }
    fn state_path(&self) -> String {
        self.state_path.clone()
    }
}

/// `text` with every `{tmp}` replaced, parsed again.
fn with_tmp(v: &Json, tmp: &str) -> Result<Json, E> {
    Ok(Json::parse(&v.dump().replace("{tmp}", tmp))?)
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files_under(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// The files the run left under `tmp`, as `gen.py`'s `collect` records them.
fn collect(tmp: &Path, tmp_text: &str, inputs: &[String]) -> Result<BTreeMap<String, Json>, E> {
    let mut files = Vec::new();
    files_under(tmp, &mut files);
    let mut out = BTreeMap::new();
    for p in files {
        let rel = p.strip_prefix(tmp)?.to_string_lossy().into_owned();
        if inputs.contains(&rel) {
            continue;
        }
        let body = std::fs::read_to_string(&p)?.replace(tmp_text, "{tmp}");
        let v = if rel.ends_with(".log") {
            let lines = body
                .lines()
                .map(|l| Json::from(l.split_once(' ').map_or("", |(_, m)| m)));
            Json::Arr(lines.collect())
        } else if rel == "calls.jsonl" {
            Json::Arr(body.lines().map(Json::parse).collect::<Result<_, _>>()?)
        } else {
            Json::from(body)
        };
        out.insert(rel, v);
    }
    Ok(out)
}

/// One case rebuilt in a temp dir and run through the port; panics on a mismatch.
fn replay(case: &Json) -> R {
    let name = text(case.get("name"), "name")?;
    let dir = tempfile::tempdir()?;
    let tmp = dir.path();
    let tmp_text = tmp.to_str().ok_or("temp path is not UTF-8")?;
    for d in case.arr("dirs") {
        std::fs::create_dir_all(tmp.join(text(Some(d), "dir")?))?;
    }
    let mut inputs = Vec::new();
    for (rel, body) in case.get("files").map(Json::entries).unwrap_or_default() {
        let p = tmp.join(rel);
        std::fs::create_dir_all(p.parent().ok_or("no parent")?)?;
        std::fs::write(&p, text(Some(body), "file")?.replace("{tmp}", tmp_text))?;
        inputs.push(rel.clone());
    }
    for (rel, hexed) in case.get("files_hex").map(Json::entries).unwrap_or_default() {
        let h = text(Some(hexed), "hex")?;
        let bytes = (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&h[i..i + 2], 16))
            .collect::<Result<Vec<u8>, _>>()?;
        std::fs::write(tmp.join(rel), bytes)?;
        inputs.push(rel.clone());
    }
    let args = case
        .arr("args")
        .iter()
        .map(|a| text(Some(a), "arg").map(|a| a.replace("{tmp}", tmp_text)))
        .collect::<Result<Vec<String>, E>>()?;
    let spec = with_tmp(case.get("spec").ok_or("spec")?, tmp_text)?;
    let mut stub = Stub {
        spec,
        log_path: format!("{tmp_text}/inbox/poll.log"),
        state_path: format!("{tmp_text}/inbox/poll-state.json"),
        logged: Vec::new(),
    };
    let got = main(&args, &mut stub, wall());
    assert_eq!(
        got.stdout.replace(tmp_text, "{tmp}"),
        text(case.get("stdout"), "stdout")?,
        "{name}: stdout (stderr: {})",
        got.stderr
    );
    assert_eq!(
        got.stderr.replace(tmp_text, "{tmp}"),
        text(case.get("stderr"), "stderr")?,
        "{name}: stderr"
    );
    assert_eq!(Some(i64::from(got.code)), case.i("exit"), "{name}: exit");
    let want: BTreeMap<String, Json> = case
        .get("outputs")
        .map(Json::entries)
        .unwrap_or_default()
        .iter()
        .cloned()
        .collect();
    assert_eq!(collect(tmp, tmp_text, &inputs)?, want, "{name}: files left");
    Ok(())
}

#[test]
fn fleet_poll_ledger_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let names = g
        .arr("cases")
        .iter()
        .map(|c| text(c.get("name"), "name"))
        .collect::<Result<Vec<&str>, E>>()?;
    // #12301: every case is pinned by name, so one dropped, filtered or added fails here.
    assert_eq!(names, CASES, "the golden's case set changed");
    for case in g.arr("cases") {
        replay(case)?;
    }
    Ok(())
}

#[test]
fn fleet_poll_ledger_golden_records_its_source() -> R {
    let g = golden()?;
    let v: serde_json::Value = serde_json::from_str(&g.dump())?;
    assert_eq!(source_problems(&v), Vec::<String>::new());
    for (script, blob) in BLOBS {
        assert_eq!(
            v["source"]["scripts"][script].as_str(),
            Some(blob),
            "{script} is not recorded at its frozen blob"
        );
    }
    let stub = g.get("stub").ok_or("stub")?;
    for n in STUBBED {
        assert!(
            stub.get("signatures").and_then(|s| s.get(n)).is_some(),
            "the stub view lacks {n}"
        );
    }
    let copied: Vec<&str> = stub.arr("copied").iter().filter_map(Json::as_str).collect();
    assert_eq!(
        copied, COPIED,
        "the names copied from the frozen fleet-poll.py"
    );
    // #12301: the frozen shim called the steps in the port's order.
    let all_ok = g.arr("cases").first().ok_or("cases")?;
    let called: Vec<&str> = all_ok
        .get("outputs")
        .map(|o| o.arr("calls.jsonl"))
        .unwrap_or_default()
        .iter()
        .map(|c| c.s("step"))
        .filter(|s| !matches!(*s, "factory_tasks.check" | "list_panes"))
        .collect();
    assert_eq!(called, STEPS, "the steps in fleet-poll.cycle order");
    Ok(())
}

/// True when `code` names the port by path: `ledger_run::` or `::ledger_run`
/// with no identifier character joined to it.
fn names_port(code: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let b: Vec<char> = code.chars().collect();
    let word: Vec<char> = "ledger_run".chars().collect();
    (0..b.len()).any(|i| {
        if !b[i..].starts_with(&word) {
            return false;
        }
        let before_ok = i == 0 || !ident(b[i - 1]);
        let after = i + word.len();
        let after_ok = after >= b.len() || !ident(b[after]);
        let path_after = b[after..].starts_with(&[':', ':']);
        let path_before = i >= 2 && b[i - 2] == ':' && b[i - 1] == ':';
        before_ok && after_ok && (path_after || path_before)
    })
}

/// #12301 wire-3: the files that may name the port; the cycle reaches it only through them.
const WIRED: [&str; 2] = [
    "poller/steps/ledger_cycle.rs",
    "poller/steps/ledger_fleet.rs",
];

// #12301 wire-3: renamed from the unreachable-from-live-entry-points pin;
// the cycle now runs the port, so the pin names its only callers instead.
#[test]
fn fleet_poll_ledger_is_reached_only_through_the_ledger_cycle() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let port = src.join("poller/steps/ledger_run.rs");
    let decl = src.join("poller/steps/mod.rs");
    let wired: Vec<PathBuf> = WIRED.iter().map(|w| src.join(w)).collect();
    let cycle = std::fs::read_to_string(src.join("poller/cycle.rs"))
        .unwrap_or_else(|e| panic!("read cycle.rs: {e}"));
    assert!(
        cycle.contains("steps::ledger_cycle::ledger_step"),
        "the cycle runs the ledger steps through ledger_cycle"
    );
    assert!(
        !cycle.contains("ledger_shim_step"),
        "the cycle no longer runs the whole Python shim"
    );
    assert!(
        port.is_file(),
        "the port lives at src/poller/steps/ledger_run.rs"
    );
    for live in ["bin", "sched", "poller", "hooks"] {
        assert!(src.join(live).is_dir(), "the walk covers src/{live}");
    }
    let mut files = Vec::new();
    files_under(&src, &mut files);
    assert!(files.len() > 50, "the walk found the sources");
    assert!(
        !files.iter().any(|p| p.starts_with(src.join("bin"))
            && p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.contains("ledger_run") || n.contains("fleet_poll_ledger")
            })),
        "the port has no binary in this slice"
    );
    let offenders: Vec<String> = files
        .iter()
        .filter(|p| **p != port && !wired.contains(*p))
        .filter(|p| {
            // #12301: an unreadable source fails the guard, never passes it.
            let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            let whole = String::from_utf8_lossy(&bytes);
            let code: &str = whole.split("#[cfg(test)]").next().unwrap_or_default();
            let t: String = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            if **p == decl {
                assert_eq!(
                    t.matches("pub mod ledger_run;").count(),
                    1,
                    "steps/mod.rs declares the port once"
                );
            }
            names_port(&t)
        })
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "callers of the ledger_run port outside {WIRED:?} (#12301): {offenders:?}"
    );
    for w in &wired {
        let code =
            std::fs::read_to_string(w).unwrap_or_else(|e| panic!("read {}: {e}", w.display()));
        assert!(names_port(&code), "{} runs the port", w.display());
    }
}
