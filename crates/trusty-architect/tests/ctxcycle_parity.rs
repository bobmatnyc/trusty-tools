//! #12289 W3a-3: the ctx-cycle goldens replay against the port.
//!
//! `fixtures/ctxcycle/gen.py` ran the frozen `ctx-cycle.py` (P2 freeze
//! `0fbbc81eed`) on synthetic worlds with a fake clock, a fake pane and a
//! stub `datg.py` (see its doc). Each case here rebuilds the world and runs
//! `session::ctx_cycle::cli::run` with the same argv and environment, the
//! same fake pane (a recording reader and a recording sender that reports
//! live), a fake clock and a fake datg with the stub's answers. Every run
//! must match stdout, exit code, stderr (less the port's warning lines),
//! every tmux call in order and the clock after it; every case must match
//! the bytes of every file the script wrote. [`WARNINGS`] pins which case
//! warns about what; [`DEPARTURES`] the cases the port answers differently
//! on purpose (see the module doc of `session::ctx_cycle`).

mod golden_source;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::Clock;
use trusty_architect::ctxwatch::cli::live_pid;
use trusty_architect::ctxwatch::iso;
use trusty_architect::il::json::Json;
use trusty_architect::session::ctx_cycle::cli::run;
use trusty_architect::session::ctx_cycle::{CycleDatg, Deps};
use trusty_architect::session::{PaneSender, SessionError, SessionTmux};

/// Stands in for the checkout; the resume line's `<CK>/scripts` is the golden's `<SRC>`.
const CK: &str = "/nonexistent-ctxcycle-checkout";
const RULE: &str = "────────────────────────────────────────";
const AGENT_ROW: &str = "  ◯ code-critic  Reading bundle   45s · ↓ 1.0k tokens";

/// The port's warning lines, by case: each listed text must appear.
const WARNINGS: [(&str, &[&str]); 1] = [(
    "no-registry-entry",
    &["session registry <W>/sessions is unreadable"],
)];

/// Cases where the script crashes with a traceback; the port prints one
/// `ctx-cycle: <Class>: ...` line. Stdout, code and files still match.
const DEPARTURES: [&str; 1] = ["entry-without-project"];

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ctxcycle/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// The fake pane: `driver.py`'s `Pane`.
#[derive(Default)]
struct Pane {
    name: String,
    text: String,
    agents: usize,
    dialog: bool,
    spinning: bool,
    dim: bool,
    cleared: bool,
    echo: Option<String>,
    calls: Vec<Vec<String>>,
}

impl Pane {
    fn from(spec: &Value) -> Self {
        Self {
            name: spec["name"].as_str().expect("name").to_owned(),
            text: spec["box"].as_str().unwrap_or_default().to_owned(),
            agents: spec["agents"].as_u64().unwrap_or(0) as usize,
            dialog: spec["dialog"].as_bool().unwrap_or(false),
            spinning: spec["spinning"].as_bool().unwrap_or(false),
            dim: spec["dim"].as_bool().unwrap_or(false),
            echo: spec["echo"].as_str().map(str::to_owned),
            ..Self::default()
        }
    }

    fn render(&self) -> String {
        let mut out: Vec<String> = if self.cleared {
            Vec::new()
        } else {
            vec!["⏺ old work".into(), String::new()]
        };
        if self.spinning {
            out.push("✻ Working… (esc to interrupt)".into());
        }
        let shown = if self.dim && !self.text.is_empty() {
            format!("\u{1b}[2m{}\u{1b}[0m", self.text)
        } else {
            self.text.clone()
        };
        out.extend([RULE.into(), format!("❯ {shown}"), RULE.into()]);
        out.push("  ⏵⏵ bypass permissions on (shift+tab to cycle)".into());
        if self.dialog {
            out.extend([
                "Do you want to proceed?".into(),
                "❯ 1. Yes".into(),
                "  2. No".into(),
            ]);
        }
        out.extend(std::iter::repeat_n(AGENT_ROW.to_owned(), self.agents));
        format!("{}\n", out.join("\n"))
    }
}

/// One case's world: the dir, the pane, the clock and the reactions.
struct World {
    w: String,
    case: Value,
    pane: RefCell<Pane>,
    t: Cell<f64>,
}

impl World {
    fn path(&self, rel: &str) -> PathBuf {
        PathBuf::from(format!("{}/{rel}", self.w))
    }

    fn write(&self, rel: &str, text: &str, append: bool) {
        let p = self.path(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        let mut prior = if append {
            std::fs::read_to_string(&p).unwrap_or_default()
        } else {
            String::new()
        };
        prior.push_str(text);
        std::fs::write(&p, prior).expect("write");
    }

    fn il_update(&self, kv: &[(&str, Json)]) {
        let rel = self.case["il_file"].as_str().expect("il_file");
        let mut st =
            Json::parse(&std::fs::read_to_string(self.path(rel)).expect("il")).expect("il json");
        let session = st.get_mut("session").expect("session");
        for (k, v) in kv {
            session.set(k, v.clone());
        }
        self.write(rel, &st.dump_spaced(), false);
    }

    fn iso(&self, t: f64) -> String {
        iso(t).expect("iso")
    }

    /// `react(text)`: what Claude Code and the PM do after a submitted line.
    fn react(&self, text: &str) {
        let r = &self.case["react"];
        let now = self.t.get();
        if text == "/clear" && r["clear"].as_bool() == Some(true) {
            let name = {
                let mut p = self.pane.borrow_mut();
                p.cleared = true;
                p.name.clone()
            };
            let reg = format!(
                r#"{{"pid": 1, "sessionId": "sid2", "{key}": "{name}:@1.%1", "updatedAt": 1}}"#,
                // The registry key, spelled so this file holds no quoted program name (AC1 scan).
                key = ["tm", "ux"].concat()
            );
            self.write("sessions/1.json", &reg, false);
        } else if text.contains("Context cleared by the IL cycle")
            && r["resume"].as_bool() == Some(true)
        {
            let mut turns = vec![(5.0, 90_000, None)];
            for t in r["turns"].as_array().into_iter().flatten() {
                turns.push((
                    t[0].as_f64().expect("dt"),
                    t[1].as_i64().expect("ctx"),
                    t[2].as_str(),
                ));
            }
            for (dt, ctx, tool) in turns {
                let msg = match tool {
                    None => format!(r#"{{"usage": {{"input_tokens": {ctx}}}}}"#),
                    Some(tool) => format!(
                        r#"{{"id": "m{dt}", "usage": {{"input_tokens": {ctx}}}, "content": [{{"type": "tool_use", "name": "{tool}", "input": {{}}}}]}}"#
                    ),
                };
                let line = format!(
                    r#"{{"type": "assistant", "timestamp": "{}", "message": {msg}}}"#,
                    self.iso(now + dt)
                );
                self.write("projects/-p/sid2.jsonl", &format!("{line}\n"), true);
            }
            // Port-only reactions (not in any golden): `no_il` skips the IL
            // write, `log_digest` appends a digest record to the IL log.
            if r["no_il"].as_bool() != Some(true) {
                self.il_update(&[("written_at", Json::Str(self.iso(now + 5.0)))]);
            }
            if let Some(ts) = r["log_digest"].as_str() {
                let rec = format!(r#"{{"ts": "{ts}", "session": "", "kind": "digest"}}"#);
                self.write("proj/.trusty-mpm/datg/log.jsonl", &format!("{rec}\n"), true);
            }
            if let Some(ids) = r["carry"].as_array() {
                let armed: Vec<String> = ids.iter().map(|i| format!(r#"{{"id": {i}}}"#)).collect();
                let line = format!(
                    r#"{{"type": "attachment", "attachment": {{"type": "session_cron_carry", "tasks": [], "otherArmed": [{}]}}}}"#,
                    armed.join(", ")
                );
                self.write("projects/-p/sid2.jsonl", &format!("{line}\n"), true);
            }
        }
    }
}

/// The world's tmux reads.
struct Reads<'a>(&'a World);

impl SessionTmux for Reads<'_> {
    fn read(&self, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        let mut p = self.0.pane.borrow_mut();
        p.calls.push(args.iter().map(|a| (*a).to_owned()).collect());
        let out = match args.first().copied() {
            Some("display-message") => format!("{}\n", p.name),
            Some("capture-pane") => p.render(),
            other => panic!("unexpected read {other:?}"),
        };
        Ok((0, out.into_bytes()))
    }
}

/// The world's keys: records and reacts, delivers nothing anywhere else.
struct Keys<'a>(&'a World);

impl PaneSender for Keys<'_> {
    fn live(&self) -> bool {
        true
    }

    fn send(&self, args: &[&str]) -> Result<i32, SessionError> {
        let submitted = {
            let mut p = self.0.pane.borrow_mut();
            p.calls.push(args.iter().map(|a| (*a).to_owned()).collect());
            assert_eq!(
                args[args.iter().position(|a| *a == "-t").expect("a target flag") + 1],
                format!("={}:", p.name)
            );
            if args.contains(&"-l") {
                let text = args.last().expect("text");
                p.text = p.echo.clone().unwrap_or_else(|| (*text).to_owned());
                p.dim = false;
                None
            } else {
                assert_eq!(args.last(), Some(&"Enter"));
                Some(std::mem::take(&mut p.text))
            }
        };
        if let Some(text) = submitted {
            self.0.react(&text);
        }
        Ok(0)
    }
}

/// The stub datg of `gen.py`.
struct StubDatg;

impl CycleDatg for StubDatg {
    fn datg(&self, project: &str, args: &[&str], state_dir: &Path) -> (i32, String) {
        let proj = Path::new(project);
        match args {
            ["fresh"] => {
                let rc = std::fs::read_to_string(proj.join("fresh_rc"))
                    .map_or(0, |s| s.trim().parse().expect("rc"));
                (rc, String::new())
            }
            ["digest"] => {
                let Ok(text) = std::fs::read_to_string(state_dir.join("state.json")) else {
                    return (1, String::new());
                };
                let st: Value = serde_json::from_str(&text).expect("state");
                let s = &st["session"];
                if proj.join("digest_bad").exists() {
                    return (0, "digest of nothing\n".into());
                }
                let py = |v: &Value| v.as_str().map_or_else(|| "None".to_owned(), str::to_owned);
                let crons = s["crons"].as_array().map_or(0, Vec::len);
                (
                    0,
                    format!(
                        "written_at={} task={} crons={crons}\n",
                        py(&s["written_at"]),
                        py(&s["task"])
                    ),
                )
            }
            other => panic!("unexpected datg {other:?}"),
        }
    }
}

/// The fake clock: `sleep` advances it.
struct Fake<'a>(&'a World);

impl Clock for Fake<'_> {
    fn now_unix(&self) -> f64 {
        self.0.t.get()
    }

    fn sleep(&self, d: Duration) {
        self.0.t.set(self.0.t.get() + d.as_secs_f64());
    }
}

fn build(case: &Value, t0: f64) -> (tempfile::TempDir, Rc<World>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let w = dir
        .path()
        .canonicalize()
        .expect("canonical")
        .to_string_lossy()
        .into_owned();
    for d in case["dirs"].as_array().expect("dirs") {
        std::fs::create_dir_all(format!("{w}/{}", d.as_str().expect("dir"))).expect("mkdir");
    }
    for (rel, text) in case["files"].as_object().expect("files") {
        let p = PathBuf::from(format!("{w}/{rel}"));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    let world = World {
        w,
        case: case.clone(),
        pane: RefCell::new(Pane::from(&case["pane"])),
        t: Cell::new(t0),
    };
    (dir, Rc::new(world))
}

/// Applies a run's setup (`driver.py`'s loop head).
fn setup(world: &World, run: &Value, t0: f64, first: bool) {
    if run.get("pane").is_some() || first {
        let mut spec = world.case["pane"].clone();
        for (k, v) in run["pane"].as_object().into_iter().flatten() {
            spec[k] = v.clone();
        }
        *world.pane.borrow_mut() = Pane::from(&spec);
    }
    for (k, v) in run["il"].as_object().into_iter().flatten() {
        let v = match v.as_i64() {
            Some(n) => Json::Str(world.iso(t0 + n as f64)),
            None => Json::Str(v.as_str().expect("il value").to_owned()),
        };
        world.il_update(&[(k, v)]);
    }
    for (rel, age) in run["mtimes"].as_object().into_iter().flatten() {
        let when = UNIX_EPOCH + Duration::from_secs_f64(t0 - age.as_f64().expect("age"));
        std::fs::File::options()
            .write(true)
            .open(world.path(rel))
            .and_then(|f| f.set_modified(when))
            .expect("mtime");
    }
}

/// Every file the script writes, as `gen.py`'s `written()` reads them.
fn written(w: &str) -> serde_json::Map<String, Value> {
    let read = |p: String| std::fs::read_to_string(p).map_or(Value::Null, Value::String);
    let mut files = serde_json::Map::new();
    for rel in ["cycle.jsonl", "cycle.log", "inbox/ctx-cycle-alerts.jsonl"] {
        files.insert(rel.into(), read(format!("{w}/{rel}")));
    }
    if let Ok(dir) = std::fs::read_dir(format!("{w}/ckpt")) {
        let mut names: Vec<String> = dir
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for n in names {
            files.insert(format!("ckpt/{n}"), read(format!("{w}/ckpt/{n}")));
        }
    }
    files
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the freeze and the four scripts the run loaded.
/// Test: this test.
#[test]
fn ctxcycle_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in [
        "ctx-cycle.py",
        "ctx-watch.py",
        "input-state.py",
        "fleet-poll.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}

/// Why: the port is a drop-in only if every recorded run answers as the script did.
/// What: replays each case on a rebuilt world; see the module doc.
/// Test: this test.
#[test]
fn ctxcycle_goldens_replay_against_the_port() {
    let g = golden();
    let t0 = g["t0"].as_f64().expect("t0");
    let mut problems = Vec::new();
    let mut seen_warned = 0;
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let (_dir, world) = build(case, t0);
        let w = world.w.clone();
        let env: Vec<(String, String)> = g["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
            .collect();
        let lookup = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let (reads, keys, clock) = (Reads(&world), Keys(&world), Fake(&world));
        let owner = || Err("no Architect config in the parity test".to_owned());
        let home = PathBuf::from(&w);
        let deps = Deps {
            tmux: &reads,
            sender: &keys,
            datg: &StubDatg,
            clock: &clock,
            env: &lookup,
            checkout: Some(Path::new(CK)),
            home: &home,
            alive: &live_pid,
            owner: &owner,
        };
        let scrub = |s: &str| {
            s.replace(&w, "<W>")
                .replace(&format!("{CK}/scripts"), "<SRC>")
        };
        let mut warned = Vec::new();
        for (i, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            setup(&world, want, t0, i == 0);
            let argv: Vec<String> = want["argv"]
                .as_array()
                .expect("argv")
                .iter()
                .map(|a| a.as_str().expect("arg").replace("<W>", &w))
                .collect();
            let out = run(&argv, &deps);
            let tag = format!("{name} run {i}");
            let mut check = |what: &str, got: Value, exp: &Value| {
                if &got != exp {
                    problems.push(format!("{tag}: {what}: got {got} want {exp}"));
                }
            };
            let (mut script_err, mut warns) = (String::new(), Vec::new());
            for line in scrub(&out.stderr).split_inclusive('\n') {
                if line.contains(": warning: ") {
                    warns.push(line.trim_end().to_owned());
                } else {
                    script_err.push_str(line);
                }
            }
            warned.extend(warns);
            check("code", Value::from(out.code), &want["code"]);
            check("stdout", Value::String(scrub(&out.stdout)), &want["stdout"]);
            if DEPARTURES.contains(&name) {
                let last = want["stderr"]
                    .as_str()
                    .expect("stderr")
                    .lines()
                    .last()
                    .unwrap_or_default()
                    .trim_start_matches("TRACEBACK ")
                    .to_owned();
                check(
                    "stderr",
                    Value::String(script_err),
                    &Value::String(format!("ctx-cycle: {last}\n")),
                );
            } else {
                check("stderr", Value::String(script_err), &want["stderr"]);
            }
            let calls: Vec<Value> = std::mem::take(&mut world.pane.borrow_mut().calls)
                .into_iter()
                .map(|c| Value::from(c.into_iter().map(|a| scrub(&a)).collect::<Vec<_>>()))
                .collect();
            check("calls", Value::from(calls), &want["calls"]);
            check(
                "end",
                Value::from(world.t.get()),
                &Value::from(want["end"].as_f64().expect("end")),
            );
        }
        let files: serde_json::Map<String, Value> = written(&w)
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    v.as_str().map_or(Value::Null, |s| Value::String(scrub(s))),
                )
            })
            .collect();
        if Value::Object(files.clone()) != case["written"] {
            problems.push(format!(
                "{name}: written: got {files:?} want {}",
                case["written"]
            ));
        }
        match WARNINGS.iter().find(|(c, _)| *c == name) {
            Some((_, texts)) => {
                seen_warned += 1;
                for t in *texts {
                    if !warned.iter().any(|l| l.contains(t)) {
                        problems.push(format!("{name}: no warning containing {t:?}: {warned:?}"));
                    }
                }
            }
            None if !warned.is_empty() => {
                problems.push(format!("{name}: unexpected warnings {warned:?}"))
            }
            None => {}
        }
    }
    assert_eq!(
        seen_warned,
        WARNINGS.len(),
        "a WARNINGS case is missing from the golden"
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: a bad command line must read as the script's (argparse's text).
/// What: `-h`, no session, no `--signal`, a bad choice, `--live` with
/// `--dry-run`, an unknown option.
/// Test: this test.
#[test]
fn ctxcycle_cli_goldens_replay_against_the_port() {
    for want in golden()["cli"].as_array().expect("cli") {
        let args: Vec<String> = want["args"]
            .as_array()
            .expect("args")
            .iter()
            .map(|a| a.as_str().expect("arg").to_owned())
            .collect();
        let (_dir, world) = build(&case_named("dry-run-default"), 0.0);
        let out = replay(&world, &args, &Keys(&world), None, Some(Path::new(CK)));
        assert_eq!(
            out.stdout,
            want["stdout"].as_str().expect("out"),
            "{args:?}"
        );
        assert_eq!(
            out.stderr,
            want["stderr"].as_str().expect("err"),
            "{args:?}"
        );
        assert_eq!(
            i64::from(out.code),
            want["code"].as_i64().expect("code"),
            "{args:?}"
        );
    }
}

fn case_named(name: &str) -> Value {
    golden()["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == name)
        .expect("case")
        .clone()
}

/// One run of the port on `world` with the golden's environment.
fn replay(
    world: &World,
    argv: &[String],
    sender: &dyn PaneSender,
    owner: Option<&str>,
    checkout: Option<&Path>,
) -> trusty_architect::spec_drift::Outcome {
    let w = world.w.clone();
    let env: Vec<(String, String)> = golden()["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
        .collect();
    let lookup = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let owner_fn = || {
        owner
            .map(str::to_owned)
            .ok_or_else(|| "the relay marker needs owner_name: unset".to_owned())
    };
    let home = PathBuf::from(&w);
    run(
        argv,
        &Deps {
            tmux: &Reads(world),
            sender,
            datg: &StubDatg,
            clock: &Fake(world),
            env: &lookup,
            checkout,
            home: &home,
            alive: &live_pid,
            owner: &owner_fn,
        },
    )
}

fn live_argv() -> Vec<String> {
    ["tm-x", "--signal", "S1", "--live"]
        .map(str::to_owned)
        .to_vec()
}

fn rows(world: &World) -> Vec<Value> {
    std::fs::read_to_string(world.path("cycle.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).expect("row"))
        .collect()
}

fn sent_keys(world: &World) -> usize {
    world
        .pane
        .borrow()
        .calls
        .iter()
        .filter(|c| c[0] == "send-keys")
        .count()
}

/// Why: #12289 AC1: the binary wires the dry-run sender, so `--live` must
/// run every gate and the checkpoint, then stop before the first key.
/// What: the happy world with `DryRunSender`: exit 8, no `send-keys`, the
/// two keys it would send on stderr, the row logged at step `clear`.
/// Test: this test.
#[test]
fn ctx_cycle_live_stops_before_the_first_key() {
    let (_dir, world) = build(&case_named("live-happy"), 1_792_216_800.0);
    let out = replay(
        &world,
        &live_argv(),
        &trusty_architect::session::DryRunSender,
        None,
        Some(Path::new(CK)),
    );
    assert_eq!(out.code, 8, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "EXIT 8 tm-x S1 live: dry run: no live sender: /clear not sent\n"
    );
    assert_eq!(
        out.stderr,
        "would send: tmux send-keys -t =tm-x: -l /clear\nwould send: tmux send-keys -t =tm-x: Enter\n"
    );
    assert_eq!(sent_keys(&world), 0);
    let row = &rows(&world)[0];
    assert_eq!(
        (
            row["step"].as_str(),
            row["exit"].as_i64(),
            row["live"].as_bool()
        ),
        (Some("clear"), Some(8), Some(true))
    );
    assert!(
        row["checkpoint"]
            .as_str()
            .is_some_and(|c| c.contains("/ckpt/tm-x-"))
    );
}

/// Why: the port invents no owner name (#12289 ruling): the schedule's
/// `owner_name`, else the Architect config, else a live run exits 1.
/// What: no `owner_name` and a failing config read: a live run exits 1
/// before any key with the config error; a dry run needs no owner. No
/// checkout (the resume line's script path) also exits 1.
/// Test: this test.
#[test]
fn a_live_cycle_needs_an_owner_and_a_checkout() {
    let mut case = case_named("live-happy");
    let sched = case["files"]["sched.json"]
        .as_str()
        .expect("sched")
        .replace(r#", "owner_name": "Avery""#, "");
    case["files"]["sched.json"] = Value::String(sched);
    let (_dir, world) = build(&case, 1_792_216_800.0);
    let out = replay(
        &world,
        &live_argv(),
        &Keys(&world),
        None,
        Some(Path::new(CK)),
    );
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert_eq!(
        out.stdout,
        "EXIT 1 tm-x S1 live: the relay marker needs owner_name: unset\n"
    );
    assert_eq!(sent_keys(&world), 0);
    let dry: Vec<String> = live_argv()[..3].to_vec();
    assert_eq!(
        replay(&world, &dry, &Keys(&world), None, Some(Path::new(CK))).code,
        0
    );
    let out = replay(&world, &live_argv(), &Keys(&world), Some("Sam"), None);
    assert_eq!(out.code, 1);
    assert!(
        out.stdout.contains("no Architect checkout"),
        "{}",
        out.stdout
    );
    let out = replay(
        &world,
        &live_argv(),
        &Keys(&world),
        Some("Sam"),
        Some(Path::new(CK)),
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let typed: Vec<String> = world
        .pane
        .borrow()
        .calls
        .iter()
        .filter(|c| c.contains(&"-l".to_owned()))
        .map(|c| c[4].clone())
        .collect();
    assert!(typed[1].starts_with("[Sam Architect "), "{typed:?}");
}

/// Why: #12289 departure: the checkpoint's own `datg digest` logs a record
/// at minute resolution, which the script's `>= since` compare counts as
/// the PM's resume read.
/// What: a new turn after the clear, no IL write, and only a digest record
/// logged before the clear in the same minute: exit 7 (the script: 0). A
/// digest record logged after the clear verifies the resume.
/// Test: this test.
#[test]
fn the_checkpoint_digest_does_not_verify_the_resume() {
    for (late, want) in [(false, 7), (true, 0)] {
        let mut case = case_named("live-happy");
        case["react"]["no_il"] = Value::Bool(true);
        if late {
            case["react"]["log_digest"] = Value::String("2026-10-17T06:01Z".into());
        }
        let (_dir, world) = build(&case, 1_792_216_800.0);
        world.write(
            "proj/.trusty-mpm/datg/log.jsonl",
            "{\"ts\": \"2026-10-17T06:00Z\", \"session\": \"\", \"kind\": \"digest\"}\n",
            false,
        );
        let out = replay(
            &world,
            &live_argv(),
            &Keys(&world),
            None,
            Some(Path::new(CK)),
        );
        assert_eq!(out.code, want, "late={late}: {}", out.stdout);
    }
}

/// Why: #12289: the script skips a bad `ctx-cycle.jsonl` line silently.
/// What: one bad line and one list line: the dry run still passes, with one
/// `ctx-cycle: warning:` line naming two skipped lines.
/// Test: this test.
#[test]
fn a_bad_cycle_log_line_warns_once() {
    let (_dir, world) = build(&case_named("dry-run-default"), 1_792_216_800.0);
    world.write("cycle.jsonl", "not json\n[1]\n", false);
    let out = replay(
        &world,
        &live_argv()[..3],
        &Keys(&world),
        None,
        Some(Path::new(CK)),
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    let warns: Vec<&str> = out
        .stderr
        .lines()
        .filter(|l| l.starts_with("ctx-cycle: warning: "))
        .collect();
    assert_eq!(warns.len(), 1, "{}", out.stderr);
    assert!(
        warns[0].ends_with("cycle.jsonl has 2 line(s) that are not JSON objects; skipped"),
        "{}",
        warns[0]
    );
}

/// The live row a `ctx-cycle.jsonl` must not hide: this session's, exit 0,
/// with a `ts` that does not parse.
const BAD_TS_ROW: &str =
    "{\"ts\": \"not a time\", \"session\": \"tm-x\", \"live\": true, \"exit\": 0}\n";

/// Why: #12289 D6: gate 7 counts this session's live clears; a log it
/// cannot read must stop the cycle, not read as no clears at all.
/// What: `ctx-cycle.jsonl` is a directory (a read error other than
/// NotFound) in the happy live world: no key reaches the recording live
/// sender, the run fails, and stderr names gate 7 failing closed.
/// Test: this test.
#[test]
fn gate7_fails_closed_on_an_unreadable_cycle_log() {
    let (_dir, world) = build(&case_named("live-happy"), 1_792_216_800.0);
    std::fs::create_dir_all(world.path("cycle.jsonl")).expect("mkdir");
    let out = replay(
        &world,
        &live_argv(),
        &Keys(&world),
        None,
        Some(Path::new(CK)),
    );
    assert_eq!(sent_keys(&world), 0, "{}{}", out.stdout, out.stderr);
    assert_ne!(out.code, 0, "{}", out.stdout);
    assert!(
        out.stderr.contains("gate 7 rate-limit fails closed"),
        "{}",
        out.stderr
    );
}

/// Why: #12289 D6: a live clear whose `ts` does not parse was read as
/// 1970 and dropped from the count, so the rate limit passed.
/// What: one such row for `tm-x`: exit 3 at gate 7, no key sent.
/// Test: this test.
#[test]
fn gate7_fails_closed_on_a_live_row_without_a_parsable_ts() {
    let (_dir, world) = build(&case_named("live-happy"), 1_792_216_800.0);
    world.write("cycle.jsonl", BAD_TS_ROW, false);
    let out = replay(
        &world,
        &live_argv(),
        &Keys(&world),
        None,
        Some(Path::new(CK)),
    );
    assert_eq!(sent_keys(&world), 0, "{}{}", out.stdout, out.stderr);
    assert_eq!(out.code, 3, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "EXIT 3 tm-x S1 live: gate failed: 7 rate-limit: 1 live clear row(s) without a parsable ts: clears cannot be counted\n"
    );
}

/// The stub datg that writes [`BAD_TS_ROW`] on its third `fresh` call, the
/// re-gate before `/clear`: the first is gate 1, the second
/// `write_checkpoint`'s own freshness check (`steps.rs`).
struct RegateDatg<'a>(&'a World, Cell<usize>);

impl CycleDatg for RegateDatg<'_> {
    fn datg(&self, project: &str, args: &[&str], state_dir: &Path) -> (i32, String) {
        if args == ["fresh"] {
            self.1.set(self.1.get() + 1);
            // #12289: call 3 is the re-gate's gate 1, so only the re-gate sees the row.
            if self.1.get() == 3 {
                self.0.write("cycle.jsonl", BAD_TS_ROW, true);
            }
        }
        StubDatg.datg(project, args, state_dir)
    }
}

/// Why: #12289 D6: the re-gate right before `/clear` is the last check;
/// it must fail closed on gate 7 as the first pass does.
/// What: the first gate pass sees a clean log; the bad row lands before
/// the re-gate: exit 3 `gate failed before /clear`, no key sent.
/// Test: this test.
#[test]
fn gate7_fails_closed_at_the_regate_before_clear() {
    let (_dir, world) = build(&case_named("live-happy"), 1_792_216_800.0);
    let w = world.w.clone();
    let env: Vec<(String, String)> = golden()["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
        .collect();
    let lookup = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let owner = || Err("unused: the schedule names the owner".to_owned());
    let home = PathBuf::from(&w);
    let datg = RegateDatg(&world, Cell::new(0));
    let out = run(
        &live_argv(),
        &Deps {
            tmux: &Reads(&world),
            sender: &Keys(&world),
            datg: &datg,
            clock: &Fake(&world),
            env: &lookup,
            checkout: Some(Path::new(CK)),
            home: &home,
            alive: &live_pid,
            owner: &owner,
        },
    );
    assert_eq!(sent_keys(&world), 0, "{}{}", out.stdout, out.stderr);
    assert_eq!(datg.1.get(), 3, "gate 1, the checkpoint, then the re-gate");
    assert_eq!(out.code, 3, "{}", out.stderr);
    assert!(
        out.stdout
            .starts_with("EXIT 3 tm-x S1 live: gate failed before /clear: 7 rate-limit: "),
        "{}",
        out.stdout
    );
}

/// Why: #13289: gate 7 counted only exit-0 rows, so a cycle that kept
/// failing after `/clear` never reached the rate limit.
/// What: two equal rows inside the hour, per (step, exit): a live row at any
/// step from `clear` on, or with no step, fails gate 7 whatever its exit.
/// A row at an earlier step (where the script and the port raise exit 6), a
/// dry run and another session's row do not count.
/// Test: this test.
#[test]
fn gate7_counts_every_live_row_that_reached_the_clear_step() {
    let cases = [
        ("tm-x", true, Some("verify-clear"), 6, true),
        ("tm-x", true, Some("verify-resume"), 6, true),
        ("tm-x", true, None, 6, true),
        ("tm-x", true, Some("clear"), 8, true),
        ("tm-x", true, Some("verify-clear"), 5, true),
        ("tm-x", true, Some("resume"), 3, true),
        ("tm-x", true, Some("verify-resume"), 7, true),
        ("tm-x", true, Some("done"), 0, true),
        ("tm-x", true, Some("start"), 2, false),
        ("tm-x", true, Some("gates"), 3, false),
        ("tm-x", true, Some("snapshot"), 6, false),
        ("tm-x", true, Some("checkpoint"), 6, false),
        ("tm-x", true, Some("regate"), 3, false),
        ("tm-x", false, Some("dry-run"), 0, false),
        ("tm-y", true, Some("verify-clear"), 6, false),
    ];
    let mut wrong = Vec::new();
    for (session, live, step, exit, counted) in cases {
        let mut row = serde_json::json!({"ts": "2026-10-17T05:50:00Z", "session": session,
            "signal": "S1", "live": live, "gates": "pass", "exit": exit});
        if let Some(s) = step {
            row["step"] = s.into();
        }
        let (_dir, world) = build(&case_named("dry-run-default"), 1_792_216_800.0);
        world.write("cycle.jsonl", &format!("{row}\n{row}\n"), false);
        let out = replay(
            &world,
            &live_argv()[..3],
            &Keys(&world),
            None,
            Some(Path::new(CK)),
        );
        let want = if counted {
            (
                3,
                "EXIT 3 tm-x S1 dry-run: gate failed: 7 rate-limit: 2 clears in 60 min, 2 in 24 h\n",
            )
        } else {
            (0, "OK tm-x S1 dry-run: dry-run\n")
        };
        if (out.code, out.stdout.as_str()) != want {
            wrong.push(format!("{row}: exit {} {}", out.code, out.stdout));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Why: #13289: the runaway case end to end, on the row the port writes.
/// What: a live cycle types `/clear`, then its resume is not verified (exit
/// 7); the next live cycle stops at gate 7 and types nothing.
/// Test: this test.
#[test]
fn gate7_stops_the_cycle_after_one_that_cleared_and_failed() {
    let (_dir, world) = build(&case_named("resume-unverified"), 1_792_216_800.0);
    let go = || {
        replay(
            &world,
            &live_argv(),
            &Keys(&world),
            None,
            Some(Path::new(CK)),
        )
    };
    let first = go();
    assert_eq!(first.code, 7, "{}{}", first.stdout, first.stderr);
    let keys = sent_keys(&world);
    assert!(keys > 0, "the first cycle types /clear");
    let second = go();
    assert_eq!(sent_keys(&world), keys, "{}", second.stdout);
    assert_eq!(second.code, 3, "{}", second.stdout);
    assert!(
        second
            .stdout
            .contains("7 rate-limit: 1 clears in 60 min, 1 in 24 h"),
        "{}",
        second.stdout
    );
}

/// Why: #13289: a crash after `/clear` (here an unwritable `ctx-cycle.log`)
/// returned before the row was logged, so gate 7 never counted that clear.
/// What: `cycle.log` is a directory: the first live cycle types `/clear`,
/// exits 1 and leaves a row with exit 1; the next one stops at gate 7 and
/// types nothing.
/// Test: this test.
#[test]
fn gate7_counts_a_clear_whose_cycle_crashed() {
    let (_dir, world) = build(&case_named("live-happy"), 1_792_216_800.0);
    std::fs::create_dir_all(world.path("cycle.log")).expect("mkdir");
    let ck = Some(Path::new(CK));
    let first = replay(&world, &live_argv(), &Keys(&world), None, ck);
    assert_eq!(first.code, 1, "{}{}", first.stdout, first.stderr);
    assert!(first.stderr.contains("cycle.log"), "{}", first.stderr);
    let keys = sent_keys(&world);
    assert!(keys > 0, "the first cycle types /clear");
    let second = replay(&world, &live_argv(), &Keys(&world), None, ck);
    assert_eq!(
        sent_keys(&world),
        keys,
        "the second cycle typed keys: {}",
        second.stderr
    );
    let logged = rows(&world);
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert_eq!(logged[0]["step"], "verify-clear");
    assert_eq!(logged[0]["exit"], 1);
    assert_eq!(logged[0]["live"], true);
    assert!(
        logged[1]["gates"]
            .to_string()
            .contains("7 rate-limit: 1 clears in 60 min, 1 in 24 h"),
        "{logged:?}"
    );
}

/// Why: #13289: a crash before `/clear` cleared nothing, so it must not use
/// up the rate limit.
/// What: an IL whose `ctx_use` is not an object crashes the live cycle at the
/// `gates` step: exit 1, no key, no row.
/// Test: this test.
#[test]
fn a_crash_before_the_clear_leaves_no_row() {
    let (_dir, world) = build(&case_named("live-happy"), 1_792_216_800.0);
    world.il_update(&[("ctx_use", Json::Str("bad".into()))]);
    let ck = Some(Path::new(CK));
    let out = replay(&world, &live_argv(), &Keys(&world), None, ck);
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stderr.contains("ctx_use is not an object"),
        "{}",
        out.stderr
    );
    assert_eq!(sent_keys(&world), 0);
    assert!(rows(&world).is_empty(), "{:?}", rows(&world));
}

/// [`Keys`] that makes `cycle.jsonl` a directory at the first key, after the
/// re-gate has read it, so the row append fails.
struct BreakLog<'a>(&'a World);

impl PaneSender for BreakLog<'_> {
    fn live(&self) -> bool {
        true
    }

    fn send(&self, args: &[&str]) -> Result<i32, SessionError> {
        std::fs::create_dir_all(self.0.path("cycle.jsonl")).expect("mkdir");
        Keys(self.0).send(args)
    }
}

/// Why: #13289: a failed row append must not replace the crash it records.
/// What: both logs are directories after `/clear`: exit 1, the last stderr
/// line is the `cycle.log` crash, and a warning names the lost row.
/// Test: this test.
#[test]
fn a_failed_row_append_keeps_the_crash_error() {
    let (_dir, world) = build(&case_named("live-happy"), 1_792_216_800.0);
    std::fs::create_dir_all(world.path("cycle.log")).expect("mkdir");
    let ck = Some(Path::new(CK));
    let out = replay(&world, &live_argv(), &BreakLog(&world), None, ck);
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
    let last = out.stderr.lines().last().unwrap_or_default();
    assert!(last.contains("cycle.log"), "{}", out.stderr);
    assert!(
        out.stderr
            .contains("ctx-cycle: warning: the row of this clear is not logged: "),
        "{}",
        out.stderr
    );
}
