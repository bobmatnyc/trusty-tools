//! #12291 W3c-2: the `ilio-stop.py` and `pending_hook_dedupe.py` goldens
//! replay against the port.
//!
//! `fixtures/hooks/gen_w3c2.py` ran the scripts in process on synthetic
//! worlds with the sibling modules and `ilio.apply_block` faked, at the
//! W3c baseline [`CHECKOUT_SHA`], which W3c-1's goldens share (#12291; the
//! P3 freeze `2088d57a4b` predates the shared `NON_OWNER` and the current
//! `owner_prompt`). Each case rebuilds the world, runs the port with the same
//! input, and must match stdout, stderr, the files written and the state
//! file. `<W>` is the world directory; `<OWNER>` the owner's name, which the
//! port reads from config and this test sets to a synthetic one.

mod golden_source;

use std::cell::RefCell;
use std::path::Path;

use golden_source::{bundled_source_problems, source_problems};
use serde_json::Value;
use trusty_architect::hooks::pending_dedupe::{
    decide_json, level_line, owner_prompt_json, throttle,
};
use trusty_architect::hooks::pending_output::{self, Sources};
use trusty_architect::hooks::py::PyErr;
use trusty_architect::hooks::{ilio_stop, pending_dedupe};

/// The Architect checkout commit the goldens were recorded from (#12502: the 400-character IL baseline;
/// #12294: re-recorded at the T20 freeze for one warn row per block and the questions-queue filter).
const CHECKOUT_SHA: &str = "8f07e79e0fab359fdeb73548e8a63be72abfd760";
/// The synthetic owner the port runs as.
const OWNER: &str = "Ann";

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks/golden_w3c2.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// #12291: the `level` cases, recorded from the bundled scripts.
fn level_golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hooks/golden_level_bundled.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn read_opt(p: &Path) -> Value {
    std::fs::read_to_string(p).map_or(Value::Null, Value::String)
}

/// Why: AC1 of #12034 for the IL Stop hook: identical stdout and exit, and the
/// same metrics row, reject counter and pass log.
/// What: every `stop` case of the golden.
/// Test: this test.
#[test]
fn ilio_stop_matches_python_goldens() {
    let g = golden();
    let cases = g["stop"].as_array().expect("cases");
    assert!(cases.len() >= 45, "{} cases", cases.len());
    let bad = stop_case_problems(&g);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13005 gap 5: at the freeze `2b2096bf06` the hook blocks on `ilio.check`,
/// the first line of `check_all`: planning problems and the dry run of the apply path
/// count, not only the grammar pass.
/// What: every case of `golden_13005_stop.json` (`fixtures/hooks/gen_13005_stop.py`),
/// replayed as `ilio_stop_matches_python_goldens` replays its own, plus its provenance.
/// Test: this test.
#[test]
fn ilio_stop_first_reject_is_check_all_at_the_freeze() {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks/golden_13005_stop.json");
    let g: Value =
        serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json");
    assert_eq!(source_problems(&g), Vec::<String>::new());
    let bad = stop_case_problems(&g);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Replays each `stop` case of golden `g` against the port; one line per case that differs.
fn stop_case_problems(g: &Value) -> Vec<String> {
    let now = g["now"].as_f64().expect("now");
    let cases = g["stop"].as_array().expect("cases");
    let mut bad = Vec::new();
    for case in cases {
        let dir = tempfile::tempdir().expect("tmp");
        let w = dir.path();
        let ws = w.to_string_lossy().into_owned();
        if let Some(l) = case["ledger"].as_str() {
            let d = w.join("il/.trusty-mpm/datg");
            std::fs::create_dir_all(&d).expect("mkdir");
            let text = if l == "ok" {
                g["state"].to_string()
            } else {
                l.to_owned()
            };
            std::fs::write(d.join("state.json"), text).expect("state");
        }
        let idir = w.join("ilio");
        if case["ilio_dir"] == true {
            std::fs::create_dir_all(&idir).expect("mkdir");
            // #12294: `metrics` seeds a warn row another verb wrote.
            for (k, n) in [
                ("rejects", "stop-rejects.json"),
                ("lib", "r-library.json"),
                ("metrics", "metrics.jsonl"),
            ] {
                if let Some(t) = case[k].as_str() {
                    std::fs::write(idir.join(n), t).expect("write");
                }
            }
        }
        if let Some(lines) = case["transcript"].as_array() {
            let text: Vec<String> = lines.iter().map(s).collect();
            std::fs::write(w.join("t.jsonl"), text.join("\n") + "\n").expect("transcript");
        }
        let mut env: Vec<(String, String)> = vec![
            ("ILIO_PROJECT".into(), format!("{ws}/il")),
            ("ILIO_DIR".into(), format!("{ws}/ilio")),
        ];
        for (k, v) in case["env"].as_object().expect("env") {
            env.push((k.clone(), s(v)));
        }
        let lookup = |k: &str| env.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
        let calls = RefCell::new(0);
        let mode = s(&case["apply"]);
        let apply = |_: &str| {
            *calls.borrow_mut() += 1;
            if mode == "ok" {
                Ok(())
            } else {
                Err(mode.clone())
            }
        };
        let ctx = ilio_stop::Context {
            env: &lookup,
            cwd: w,
            checkout: &w.join("checkout"),
            dir: &idir,
            now,
            pane_session: &|_| None,
            apply: &apply,
        };
        let stdin = s(&case["stdin"]).replace("<W>", &ws);
        let out = ilio_stop::run(stdin.as_bytes(), &ctx);
        let mut files = serde_json::Map::new();
        if let Ok(rd) = std::fs::read_dir(&idir) {
            let mut names: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for n in names.into_iter().filter(|n| n != "r-library.json") {
                let t = std::fs::read_to_string(idir.join(&n))
                    .expect("read")
                    .replace(&ws, "<W>");
                files.insert(n, Value::String(t));
            }
        }
        let stderr = out
            .warning
            .as_ref()
            .map_or_else(String::new, |w| format!("{w}\n"));
        let got = (
            out.stdout.replace(&ws, "<W>"),
            i64::from(out.exit),
            stderr,
            *calls.borrow(),
            Value::Object(files),
        );
        let want = (
            s(&case["stdout"]),
            case["exit"].as_i64().expect("exit"),
            s(&case["stderr"]),
            usize::try_from(case["applied"].as_u64().expect("applied")).expect("usize"),
            case["files"].clone(),
        );
        if got != want {
            bad.push(format!(
                "{}: got {got:?} ({:?})\n   want {want:?}",
                case["name"], out.error
            ));
        }
    }
    bad
}

/// #12294: the golden's `questions_rc` fake (`q`): none is a session that is down, `raise`
/// an error, else the `queue` when `up`.
fn questions_fake(q: &Value) -> Result<Vec<String>, PyErr> {
    if let Some(r) = raised(q) {
        return Err(r);
    }
    if q["up"] != true {
        return Ok(Vec::new());
    }
    Ok(q["queue"]
        .as_array()
        .map_or_else(Vec::new, |v| v.iter().map(s).collect()))
}

/// The value a dedupe function returned, as the golden records it.
fn verdict(r: Result<Option<String>, PyErr>) -> (Value, Value) {
    match r {
        Ok(v) => (v.map_or(Value::Null, Value::String), Value::Null),
        Err(e) => (Value::Null, Value::String(e.kind)),
    }
}

/// Why: the throttles decide what the Architect is told each tool call; the
/// state file they share must evolve exactly as the script's does.
/// What: every `decide`, `level`, `unread` and `intake` case: the return (or
/// the exception type) and the state file after.
/// Test: this test.
#[test]
fn pending_dedupe_matches_python_goldens() {
    let g = golden();
    // #12291: the `level` cases are the bundled level_line's (gen_level_bundled.py).
    let lg = level_golden();
    let now = g["now"].as_f64().expect("now");
    assert_eq!(lg["now"].as_f64(), Some(now));
    let mut bad = Vec::new();
    for sec in ["decide", "level", "unread", "intake"] {
        let cases = if sec == "level" {
            &lg["level"]
        } else {
            &g["dedupe"][sec]
        };
        for case in cases.as_array().expect("cases") {
            let dir = tempfile::tempdir().expect("tmp");
            let p = dir.path().join("state.json");
            if let Some(t) = case["state"].as_str() {
                std::fs::write(&p, t).expect("state");
            }
            let a = &case["args"];
            let queued = || questions_fake(&a["q"]);
            let r = match sec {
                "decide" => decide_json(
                    &a["items"].to_string(),
                    &p,
                    &s(&a["session"]),
                    now,
                    &s(&a["us"]),
                    &s(&a["reason"]),
                    &queued,
                ),
                "level" => level_line(&p, "s1", &s(&a["level"]), now, None),
                "unread" => throttle(&p, "unread:s1", &s(&a["text"]), a["force"] == true, now),
                _ => throttle(&p, "intake:s1", &s(&a["text"]), false, now),
            };
            let got = (verdict(r), read_opt(&p));
            let want = (
                (case["ret"].clone(), case["raises"].clone()),
                case["after"].clone(),
            );
            if got != want {
                bad.push(format!(
                    "{sec} {}: got {got:?}\n   want {want:?}",
                    case["name"]
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The `additionalContext` of a hook run's stdout, `Null` for no output.
fn context_of(stdout: &str) -> Value {
    if stdout.is_empty() {
        return Value::Null;
    }
    let v: Value = serde_json::from_str(stdout).expect("hook json");
    v["hookSpecificOutput"]["additionalContext"].clone()
}

/// Why: #13855: a `[SECONDARY USER <name> via` prompt printed the owner's
/// technical level; the bundled hook prints that user's own, or `pm`.
/// What: every `hook` case of `golden_level_bundled.json` (the bundled
/// `build_output`, step by step, over a synthetic users directory): the port's
/// `additionalContext` after each step (no error, no stderr line) and the
/// state file after the case.
/// Test: this test.
#[test]
fn secondary_user_level_line_matches_the_bundled_python() {
    let g = level_golden();
    let now = g["now"].as_f64().expect("now");
    let cases = g["hook"].as_array().expect("hook cases");
    assert!(cases.len() >= 15, "{} cases", cases.len());
    let mut bad = Vec::new();
    for case in cases {
        let dir = tempfile::tempdir().expect("tmp");
        let users = dir.path().join("users");
        std::fs::create_dir(&users).expect("users");
        for (name, text) in case["users"].as_object().expect("users") {
            std::fs::write(users.join(name), s(text)).expect("user file");
        }
        let p = dir.path().join("state.json");
        let fake = Fake {
            src: serde_json::json!({"level": case["owner_level"],
                "users_dir": users.to_string_lossy()}),
            calls: RefCell::new(Vec::new()),
        };
        let ctx = pending_output::Context {
            state_path: &p,
            now,
            owner_name: OWNER,
        };
        for (i, step) in case["steps"].as_array().expect("steps").iter().enumerate() {
            let out = pending_output::run(step["d"].to_string().as_bytes(), &fake, &ctx);
            let got = (
                context_of(&out.stdout),
                out.error.clone(),
                out.warning.clone(),
            );
            let want = (step["context"].clone(), None, None);
            if got != want {
                bad.push(format!(
                    "{} step {i}: got {got:?}\n   want {want:?}",
                    case["name"]
                ));
            }
        }
        if read_opt(&p) != case["after"] {
            bad.push(format!(
                "{} state: got {:?}\n   want {:?}",
                case["name"],
                read_opt(&p),
                case["after"]
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13855: the profile pattern is hand-matched in the port, so its edges
/// (case folds, line ends, backticks) and the name rule need the script's answers.
/// What: every `read_user` case of `golden_level_bundled.json`: `read_user`
/// over a users directory holding only that profile (or nothing) gives the
/// bundled level.
/// Test: this test.
#[test]
fn read_user_matches_the_bundled_python() {
    let g = level_golden();
    let cases = g["read_user"].as_array().expect("read_user cases");
    assert!(cases.len() >= 15, "{} cases", cases.len());
    let mut bad = Vec::new();
    for case in cases {
        let dir = tempfile::tempdir().expect("tmp");
        let name = s(&case["name"]);
        if let Some(text) = case["profile"].as_str() {
            std::fs::write(dir.path().join(format!("{name}.md")), text).expect("profile");
        }
        let got = trusty_architect::technical_level::read_user(&name, dir.path());
        if Some(got) != case["level"].as_str() {
            bad.push(format!("{name:?} {}: got {got}", case["profile"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: an owner prompt records presence and acks reminders; a machine
/// prompt must never count as the owner (shared `NON_OWNER`).
/// What: every `owner` case of the golden.
/// Test: this test.
#[test]
fn owner_prompt_matches_python_goldens() {
    let g = golden();
    for case in g["dedupe"]["owner"].as_array().expect("cases") {
        let d = case["d"].to_string();
        assert_eq!(owner_prompt_json(&d), case["ret"] == true, "{d}");
    }
    assert_eq!(pending_dedupe::REMIND_SECS, 900.0);
}

/// The fake sibling modules a `build` case describes.
struct Fake {
    src: Value,
    calls: RefCell<Vec<Value>>,
}

fn raised(v: &Value) -> Option<PyErr> {
    let r = v.get("raise")?.as_array()?;
    Some(PyErr::new(r[0].as_str()?, s(&r[1])))
}

fn or_raise(v: &Value) -> Result<&Value, PyErr> {
    raised(v).map_or(Ok(v), Err)
}

impl Fake {
    fn get(&self, k: &str) -> &Value {
        self.src.get(k).unwrap_or(&Value::Null)
    }
    fn text(&self, k: &str, default: &str) -> Result<String, PyErr> {
        match self.src.get(k) {
            None => Ok(default.to_owned()),
            Some(v) => or_raise(v).map(s),
        }
    }
    fn remind(&self) -> Value {
        self.src
            .get("remind")
            .cloned()
            .unwrap_or(serde_json::json!({"exists": false}))
    }
}

impl Sources for Fake {
    fn record_signal(&self, _: f64) -> Result<(), PyErr> {
        self.calls
            .borrow_mut()
            .push(serde_json::json!(["record_signal", "turn in tm-architect"]));
        or_raise(self.get("record_signal")).map(|_| ())
    }
    fn sync_signal(&self, _: f64) -> Result<(), PyErr> {
        self.calls
            .borrow_mut()
            .push(serde_json::json!(["sync_signal"]));
        or_raise(self.get("sync_signal")).map(|_| ())
    }
    fn pending(&self) -> Result<String, PyErr> {
        or_raise(self.src.get("pending").unwrap_or(&serde_json::json!([]))).map(Value::to_string)
    }
    fn effective(&self, _: f64) -> Result<(String, String), PyErr> {
        let e = self
            .src
            .get("effective")
            .cloned()
            .unwrap_or(serde_json::json!({}));
        or_raise(&e).map(|e| (s(&e["state"]), s(&e["reason"])))
    }
    fn level(&self) -> Result<String, PyErr> {
        self.text("level", "pm")
    }
    fn user_level(&self, name: &str) -> Result<String, PyErr> {
        // #13855: the users directory a `hook` case writes; without one no user is known.
        Ok(match self.src.get("users_dir").and_then(Value::as_str) {
            Some(dir) => trusty_architect::technical_level::read_user(name, Path::new(dir)),
            None => trusty_architect::technical_level::DEFAULT,
        }
        .to_owned())
    }
    fn inject_block(&self, _: f64) -> Result<String, PyErr> {
        self.text("inject", "")
    }
    fn resolve_names(&self, _: &str) -> Result<String, PyErr> {
        self.text("names", "")
    }
    fn intake(&self) -> Result<String, PyErr> {
        self.text("intake", "")
    }
    fn remind_ready(&self) -> Result<bool, PyErr> {
        Ok(self.remind()["exists"] == true)
    }
    fn remind_ack(&self, prompt: &str, _: f64) -> Result<(Vec<String>, Vec<String>), PyErr> {
        self.calls
            .borrow_mut()
            .push(serde_json::json!(["ack", prompt]));
        let r = self.remind();
        let ack = r.get("ack").cloned().unwrap_or(serde_json::json!([[], []]));
        let ack = or_raise(&ack)?;
        let list = |v: &Value| {
            v.as_array()
                .map(|a| a.iter().map(s).collect())
                .unwrap_or_default()
        };
        Ok((list(&ack[0]), list(&ack[1])))
    }
    fn remind_footer(&self, _: f64) -> Result<Option<String>, PyErr> {
        let r = self.remind();
        let rows = r.get("rows").cloned().unwrap_or(serde_json::json!([]));
        if or_raise(&rows)?.as_array().is_none_or(Vec::is_empty) {
            return Ok(None);
        }
        or_raise(&r["footer"]).map(|f| Some(s(f)))
    }
    fn stalled_line(&self) -> Result<String, PyErr> {
        or_raise(self.get("stalled_state"))?;
        self.text("stalled", "")
    }
    fn unasked_line(&self) -> Result<String, PyErr> {
        self.text("unasked", "")
    }
    fn tick(&self, _: f64) -> Result<(), PyErr> {
        or_raise(self.get("tick")).map(|_| ())
    }
}

/// Why: the hook's context text, stderr and state file match the script's
/// on every guard arm (a failing source says so, or logs, or ends the run).
/// What: every `build` case: stdout, stderr, the source calls made and the
/// state file after.
/// Test: this test.
#[test]
fn pending_build_output_matches_python_goldens() {
    let g = golden();
    let now = g["now"].as_f64().expect("now");
    let mut bad = Vec::new();
    for case in g["dedupe"]["build"].as_array().expect("cases") {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("state.json");
        if let Some(t) = case["state"].as_str() {
            std::fs::write(&p, t).expect("state");
        }
        let fake = Fake {
            src: case["src"].clone(),
            calls: RefCell::new(Vec::new()),
        };
        let ctx = pending_output::Context {
            state_path: &p,
            now,
            owner_name: OWNER,
        };
        let out = pending_output::run(case["d"].to_string().as_bytes(), &fake, &ctx);
        let stderr = out
            .warning
            .as_ref()
            .map_or_else(String::new, |w| format!("{w}\n"));
        let got = (
            out.stdout.clone(),
            stderr,
            out.error.is_some(),
            Value::Array(fake.calls.borrow().clone()),
            read_opt(&p),
        );
        let want = (
            s(&case["stdout"]).replace("<OWNER>", OWNER),
            s(&case["stderr"]),
            case.get("raises").is_some(),
            case["calls"].clone(),
            case.get("after").cloned().unwrap_or(Value::Null),
        );
        if got != want {
            bad.push(format!("{}: got {got:?}\n   want {want:?}", case["name"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: #13871: a secondary user's message recorded an owner signal, acked
/// reminders and earned a `NAMES` line.
/// What: `pending_output::run` on a prompt that starts with the marker, leading
/// whitespace or not, makes only the `sync_signal` call and prints no names;
/// the marker later in the text, or in another case, stays the owner's, as in
/// the bundled `pending_hook_dedupe.py`.
/// Test: this test.
#[test]
fn a_secondary_user_prompt_gives_no_owner_signal_or_names() {
    for (prompt, owner) in [
        ("[SECONDARY USER zz via slack req r1]\nack aq-T01#1", false),
        ("\u{a0}\n[SECONDARY USER zz via slack req r1]\nhi", false),
        ("what does [SECONDARY USER zz via slack] mean?", true),
        ("[secondary user zz via slack] hi", true),
    ] {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("state.json");
        let fake = Fake {
            src: serde_json::json!({"names": "NAMES: zz",
                "remind": {"exists": true, "ack": [[], []], "rows": []}}),
            calls: RefCell::new(Vec::new()),
        };
        let ctx = pending_output::Context {
            state_path: &p,
            now: 1000.0,
            owner_name: OWNER,
        };
        let d = serde_json::json!({"hook_event_name": "UserPromptSubmit",
            "session_id": "s1", "prompt": prompt});
        let out = pending_output::run(d.to_string().as_bytes(), &fake, &ctx);
        assert!(out.error.is_none(), "{prompt:?}: {:?}", out.error);
        let want = if owner {
            serde_json::json!([
                ["record_signal", "turn in tm-architect"],
                ["sync_signal"],
                ["ack", prompt]
            ])
        } else {
            serde_json::json!([["sync_signal"]])
        };
        assert_eq!(Value::Array(fake.calls.take()), want, "{prompt:?}");
        assert_eq!(out.stdout.contains("NAMES: zz"), owner, "{prompt:?}");
    }
}

/// Why: #13875: the guard adds no marker when it cannot promote a request, so a
/// prompt hook that fails must not drop the one line that says so.
/// What: `pending_output::run_guarded` with a request staged and a pending
/// source that raises: the error is kept and stdout is the `GUARDED TURN:`
/// context; with none staged, or for a poll, stdout is empty.
/// Test: this test.
#[test]
fn a_guarded_prompt_keeps_its_line_past_a_raise() {
    for (staged, extra, kept) in [
        (true, serde_json::json!({}), true),
        (false, serde_json::json!({}), false),
        (
            true,
            serde_json::json!({"prompt": "[poll 11:20Z] go"}),
            false,
        ),
    ] {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("state.json");
        let fake = Fake {
            src: serde_json::json!({"pending": {"raise": ["ValueError", "bad store"]}}),
            calls: RefCell::new(Vec::new()),
        };
        let ctx = pending_output::Context {
            state_path: &p,
            now: 1000.0,
            owner_name: OWNER,
        };
        let mut d = serde_json::json!({"hook_event_name": "UserPromptSubmit",
            "session_id": "s1", "prompt": "hi"});
        if let (Some(o), Value::Object(e)) = (d.as_object_mut(), extra) {
            o.extend(e);
        }
        let out = pending_output::run_guarded(d.to_string().as_bytes(), staged, &fake, &ctx);
        assert!(out.error.is_some(), "{staged} {d}");
        assert_eq!(out.stdout.contains("GUARDED TURN: "), kept, "{staged} {d}");
        assert_eq!(out.stdout.is_empty(), !kept, "{staged} {d}");
    }
}

/// Why: a golden is parity evidence only against the scripts it came from.
/// What: the `source` record names [`CHECKOUT_SHA`] and both hook scripts,
/// and every provenance check of `source_problems` holds.
/// Test: this test.
#[test]
fn hooks_w3c2_golden_records_its_source() {
    let g = golden();
    assert_eq!(g["source"]["commit"], CHECKOUT_SHA);
    // #12291: the baseline is in FREEZES now, so no provenance problem is filtered.
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for n in ["ilio-stop.py", "pending_hook_dedupe.py", "ilio.py"] {
        assert!(g["source"]["scripts"].get(n).is_some(), "{n} has no source");
    }
    // #12291: technical_level.py ran from the bundled copy, for this golden and the level golden.
    for g in [&g, &level_golden()] {
        assert_eq!(bundled_source_problems(g), Vec::<String>::new());
        assert!(
            g["bundled_source"]["scripts"]
                .get("technical_level.py")
                .is_some()
        );
    }
}
