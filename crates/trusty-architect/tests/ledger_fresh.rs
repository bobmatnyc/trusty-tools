//! #11366: the Rust fresh/ready verdict equals `datg.py fresh` / `ready`.
//!
//! Each case is a store directory: the four scrubbed fixture stores, plus
//! variants of `pm-small` that are stale, lack a SESSION block, or cannot be
//! read. Every case asserts its expected code; when `python3` is on PATH the
//! same directory is also run through the bundled `datg.py` and the codes
//! (and `fresh`'s one line) must match.
//!
//! #12294: `fresh` also applies the act-gap rule of `datg.py` at Architect
//! `82c838b8b2` and `78fc1e2888` (an unreadable act log, or a SESSION block
//! older than the newest act by more than the gap, is stale). The bundled
//! `datg.py` predates it, so the gap cases compare against
//! `$TRUSTY_ARCHITECT_DATG_PY` when it names a post-drift script, and replay
//! the golden `tests/fixtures/fresh/golden.json` recorded at `78fc1e2888`
//! without python3. `ready` keeps `datg_ready`'s rule: no act gap.
//! With `ARCHITECT_PARITY_GATE` set, a missing python3 or post-drift script fails
//! the test and the compared cases are counted (`tests/python_gate`).

mod python_gate;

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use python_gate::{Tally, assert_gate_names, expect_exit, skip};
use serde_json::{Value, json};
use trusty_architect::ledger::fresh::{Verdict, fresh, ready, state_dir};

type R = Result<(), Box<dyn std::error::Error>>;
/// (name, store dir, expected fresh code, expected ready code).
type Case = (String, PathBuf, i32, i32);

/// The [`Tally`] row of the act-gap comparisons.
const GAP_WRITER: &str = "datg.py fresh (act gap)";

/// pm-small's `written_epoch`.
const WRITTEN: i64 = 1_792_573_814;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ledger")
}

fn datg_py() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../python/trusty-architect/scripts/datg.py")
}

/// The stdout of `datg.py --state-dir <dir> <verb>`, which must exit `want`; `None` without python3.
fn python(name: &str, dir: &Path, verb: &str, want: i32) -> Option<String> {
    python_at(&datg_py(), name, dir, verb, want)
}

/// [`python`] against the script at `script`.
fn python_at(script: &Path, name: &str, dir: &Path, verb: &str, want: i32) -> Option<String> {
    if !script.is_file() {
        skip(&format!("{} is missing", script.display()));
    }
    let out = Command::new("python3")
        .arg(script)
        .args(["--project"])
        .arg(dir)
        .arg("--state-dir")
        .arg(dir)
        .arg(verb)
        .output();
    let Ok(out) = out else {
        skip("python3 does not run");
        return None;
    };
    expect_exit(
        &format!("{name}: {verb} by {}", script.display()),
        out.status.code(),
        &String::from_utf8_lossy(&out.stderr),
        &[want],
    );
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Copies fixture `store` into `root/<name>` and returns it.
fn copy(root: &Path, store: &str, name: &str) -> std::io::Result<PathBuf> {
    let dir = root.join(name);
    fs::create_dir_all(&dir)?;
    for e in fs::read_dir(fixtures().join(store))? {
        let e = e?;
        fs::copy(e.path(), dir.join(e.file_name()))?;
    }
    Ok(dir)
}

fn edit_state(dir: &Path, f: impl FnOnce(&mut Value)) -> R {
    let p = dir.join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&p)?)?;
    f(&mut st);
    fs::write(p, serde_json::to_string(&st)?)?;
    Ok(())
}

/// Builds every case: (name, dir, expected fresh code, expected ready code).
fn cases(root: &Path) -> Result<Vec<Case>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    for (store, f, r) in [
        ("pm-medium", 0, 0),
        ("pm-over-refuse", 1, 1),
        ("pm-over-warn", 0, 0),
        ("pm-small", 0, 0),
    ] {
        out.push((store.to_owned(), fixtures().join(store), f, r));
    }
    let stale = copy(root, "pm-small", "stale")?;
    fs::write(
        stale.join("stamp.json"),
        json!({"changed_epoch": WRITTEN + 30}).to_string(),
    )?;
    out.push(("stale: changed after the write".into(), stale, 1, 1));
    let rewritten = copy(root, "pm-small", "rewritten")?;
    fs::write(
        rewritten.join("stamp.json"),
        json!({"changed_epoch": WRITTEN + 30, "v": 1}).to_string(),
    )?;
    out.push(("a write after the stamp's v".into(), rewritten, 0, 0));
    let no_session = copy(root, "pm-small", "no-session")?;
    edit_state(&no_session, |st| {
        st.as_object_mut().map(|o| o.remove("session"));
    })?;
    out.push(("missing SESSION block".into(), no_session, 1, 1));
    let minute = copy(root, "pm-small", "minute")?;
    edit_state(&minute, |st| {
        st["session"]
            .as_object_mut()
            .map(|o| o.remove("written_epoch"));
    })?;
    // 09:10:40Z floors to 09:10, the write's own minute: still fresh.
    fs::write(
        minute.join("stamp.json"),
        json!({"changed_epoch": 1_792_573_840}).to_string(),
    )?;
    out.push(("minute precision, same minute".into(), minute, 0, 0));
    let garbage = copy(root, "pm-small", "garbage")?;
    fs::write(garbage.join("state.json"), "{not json")?;
    out.push(("unreadable state.json".into(), garbage, 2, 2));
    let shape = copy(root, "pm-small", "shape")?;
    edit_state(&shape, |st| st["v"] = json!("7"))?;
    out.push(("bad shape".into(), shape, 2, 2));
    let missing = root.join("missing");
    fs::create_dir_all(&missing)?;
    out.push(("missing state.json".into(), missing, 2, 2));
    Ok(out)
}

#[test]
fn rust_verdict_equals_datg_py_on_every_case() -> R {
    let tmp = tempfile::tempdir()?;
    let mut ran_python = false;
    let mut tally = Tally::new(
        "ledger_fresh::rust_verdict_equals_datg_py_on_every_case",
        &["datg.py fresh", "datg.py ready"],
    );
    for (name, dir, want_fresh, want_ready) in cases(tmp.path())? {
        let f = fresh(&dir, None, None, 0.0);
        let r = ready(&dir, None, None, 0.0);
        assert_eq!(f.code, want_fresh, "{name}: fresh {f:?}");
        assert_eq!(r.code, want_ready, "{name}: ready {r:?}");
        // Python must exit with Rust's code.
        if let Some(line) = python(&name, &dir, "fresh", f.code) {
            ran_python = true;
            // A code-2 line carries the JSON parser's own error text.
            if f.code != 2 {
                assert_eq!(line, f.reasons[0], "{name}: fresh line vs datg.py");
            }
            tally.add("datg.py fresh", 1);
            python(&name, &dir, "ready", r.code).ok_or("python ready")?;
            tally.add("datg.py ready", 1);
        }
    }
    if !ran_python {
        eprintln!("python3 not found: expected codes checked, datg.py parity not run");
    }
    tally.finish();
    Ok(())
}

#[test]
fn a_stale_write_and_a_read_error_are_never_ok() -> R {
    let tmp = tempfile::tempdir()?;
    for (name, dir, want, _) in cases(tmp.path())? {
        assert_eq!(fresh(&dir, None, None, 0.0).ok(), want == 0, "{name}");
    }
    let old = fresh(
        &fixtures().join("pm-small"),
        None,
        Some(10.0),
        (WRITTEN + 601) as f64,
    );
    assert_eq!(old.code, 1, "{old:?}");
    assert!(
        old.reasons[0].starts_with("stale: write older than 10 min"),
        "{old:?}"
    );
    Ok(())
}

#[test]
fn a_non_object_item_makes_the_gate_unreadable() -> R {
    // #12298: `datg.py ready` exits 1 with a traceback here; the gate answers 2, never ready.
    let tmp = tempfile::tempdir()?;
    assert_eq!(ready(&fixtures().join("pm-small"), None, None, 0.0).code, 0);
    for list in ["goals", "tasks"] {
        // pm-small holds three items in each list: index 0 is first, 2 is middle, 3 is last.
        for (at, bad) in [(0, json!("x")), (2, Value::Null), (3, json!(7))] {
            let dir = copy(tmp.path(), "pm-small", &format!("{list}-{at}"))?;
            edit_state(&dir, move |st| {
                if let Some(a) = st[list].as_array_mut() {
                    a.insert(at, bad);
                }
            })?;
            let r = ready(&dir, None, None, 0.0);
            assert_eq!(r.code, 2, "{list}[{at}]: {r:?}");
            let want = format!(
                "the Intent Ledger cannot be read (state.json {list}[{at}] is not an object)"
            );
            assert_eq!(r.reasons, [want], "{list}[{at}]");
        }
    }
    Ok(())
}

#[test]
fn the_gate_reads_owed_none_by_truthiness() -> R {
    // #12298: `ready` takes the owed rule from `unmet`: only a truthy `owed_none` replaces `owed`.
    let tmp = tempfile::tempdir()?;
    let table = [
        (json!(false), 1),
        (Value::Null, 1),
        (json!(0), 1),
        (json!(0.0), 1),
        (json!(""), 1),
        (json!([]), 1),
        (json!({}), 1),
        (json!(true), 0),
        (json!(1), 0),
        (json!("yes"), 0),
        (json!([0]), 0),
    ];
    for (i, (owed_none, want)) in table.into_iter().enumerate() {
        let shown = owed_none.to_string();
        let dir = copy(tmp.path(), "pm-small", &format!("owed-none-{i}"))?;
        edit_state(&dir, move |st| {
            if let Some(ses) = st["session"].as_object_mut() {
                ses.remove("owed");
                ses.insert("owed_none".to_owned(), owed_none);
            }
        })?;
        let r = ready(&dir, None, None, 0.0);
        assert_eq!(r.code, want, "owed_none={shown}: {r:?}");
        if want == 1 {
            assert_eq!(
                r.reasons,
                ["what is owed is not recorded"],
                "owed_none={shown}"
            );
        }
    }
    Ok(())
}

#[test]
fn state_dir_picks_the_named_session_only_when_it_holds_a_state() -> R {
    let tmp = tempfile::tempdir()?;
    let base = tmp.path().join(".trusty-mpm/datg");
    assert_eq!(state_dir(tmp.path(), Some("tm-architect")), base);
    fs::create_dir_all(base.join("tm-architect"))?;
    fs::write(base.join("tm-architect/state.json"), "{}")?;
    assert_eq!(
        state_dir(tmp.path(), Some("tm-architect")),
        base.join("tm-architect")
    );
    assert_eq!(state_dir(tmp.path(), None), base);
    Ok(())
}

/// #12294: the `datg.py` carrying the act-gap rule (Architect `82c838b8b2`,
/// `78fc1e2888`): `$TRUSTY_ARCHITECT_DATG_PY` when set, else the bundled copy;
/// `None` when the chosen script is missing or predates the rule; that skip prints
/// one `SKIP python parity` line per run.
fn post_drift_datg_py() -> Option<PathBuf> {
    let path = std::env::var_os("TRUSTY_ARCHITECT_DATG_PY").map_or_else(datg_py, PathBuf::from);
    if fs::read_to_string(&path).is_ok_and(|t| t.contains("def newest_act(")) {
        return Some(path);
    }
    skip(&format!(
        "TRUSTY_ARCHITECT_DATG_PY must name a datg.py with the act-gap rule ({} is missing or has none)",
        path.display()
    ));
    static SKIP: std::sync::Once = std::sync::Once::new();
    SKIP.call_once(|| {
        // #12294: written to the process stderr, not `eprintln!`, which libtest captures on a pass.
        let _ = writeln!(
            std::io::stderr(),
            "SKIP python parity: set TRUSTY_ARCHITECT_DATG_PY to a post-drift datg.py ({} has no act-gap rule)",
            path.display()
        );
    });
    None
}

/// #12294: `f` equals post-drift `datg.py fresh` on `dir` (code and stdout line), when one runs;
/// a compared case is counted in `tally`.
fn gap_parity(tally: &mut Tally, name: &str, dir: &Path, f: &Verdict) {
    let Some(script) = post_drift_datg_py() else {
        return;
    };
    if let Some(line) = python_at(&script, name, dir, "fresh", f.code) {
        assert_eq!(line, f.reasons[0], "{name}: fresh line vs datg.py");
        tally.add(GAP_WRITER, 1);
    }
}

/// #12294: a gate run without a post-drift script fails and names the variable; a plain run skips.
#[test]
fn the_gate_names_an_unset_post_drift_script() {
    assert_gate_names(
        "fresh_config_gap_overrides_default",
        &["TRUSTY_ARCHITECT_DATG_PY"],
        &[],
        "TRUSTY_ARCHITECT_DATG_PY must name a datg.py",
    );
}

/// #12294: the bundled-script comparison fails a gate run that has no python3 on `PATH`.
#[test]
fn the_gate_names_a_missing_python() -> R {
    let empty = tempfile::tempdir()?;
    assert_gate_names(
        "rust_verdict_equals_datg_py_on_every_case",
        &[],
        &[("PATH", empty.path())],
        "python3 does not run",
    );
    Ok(())
}

/// Appends one `act` line with time `ts` to `dir`'s `log.jsonl`, as `datg.append_log` writes it.
fn act_at(dir: &Path, ts: &str) -> R {
    let p = dir.join("log.jsonl");
    let mut text = fs::read_to_string(&p).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let rec =
        json!({"ts": ts, "kind": "act", "session": "", "who": "architect", "what": "merged PR 1"});
    text.push_str(&format!("{rec}\n"));
    fs::write(p, text)?;
    Ok(())
}

/// #12294: a SESSION block more than `FRESH_GAP_S` (3600 s) older than the newest act is stale.
#[test]
fn fresh_is_stale_when_session_written_at_trails_newest_act_by_over_gap() -> R {
    let tmp = tempfile::tempdir()?;
    let mut tally = Tally::new(
        "ledger_fresh::fresh_is_stale_when_session_written_at_trails_newest_act_by_over_gap",
        &[GAP_WRITER],
    );
    // pm-small wrote at 09:10:14Z (`WRITTEN`); 10:11Z is 3646 s later, past the gap.
    let past = copy(tmp.path(), "pm-small", "past-gap")?;
    act_at(&past, "2026-10-21T10:11Z")?;
    let f = fresh(&past, None, None, 0.0);
    assert_eq!(f.code, 1, "{f:?}");
    assert_eq!(
        f.reasons,
        [
            "stale: SESSION block 60 min older than the newest act 2026-10-21T10:11Z; written_at=2026-10-21T09:10Z"
        ]
    );
    // `datg_ready.op_ready` asks `datg_read.op_fresh`, which has no act rule.
    assert_eq!(ready(&past, None, None, 0.0).code, 0);
    gap_parity(&mut tally, "past the gap", &past, &f);
    // 10:10Z is 3586 s after the write: inside the gap.
    let within = copy(tmp.path(), "pm-small", "within-gap")?;
    act_at(&within, "2026-10-21T10:10Z")?;
    let f = fresh(&within, None, None, 0.0);
    assert_eq!(f.code, 0, "{f:?}");
    gap_parity(&mut tally, "within the gap", &within, &f);
    tally.finish();
    Ok(())
}

/// #12294: an act log that exists but cannot be read may hold a newer act: stale (`78fc1e2888`).
#[test]
fn fresh_unreadable_act_log_is_stale() -> R {
    let tmp = tempfile::tempdir()?;
    let mut tally = Tally::new(
        "ledger_fresh::fresh_unreadable_act_log_is_stale",
        &[GAP_WRITER],
    );
    let dir = copy(tmp.path(), "pm-small", "log-dir")?;
    fs::remove_file(dir.join("log.jsonl"))?;
    fs::create_dir(dir.join("log.jsonl"))?;
    let f = fresh(&dir, None, None, 0.0);
    assert_eq!(f.code, 1, "{f:?}");
    assert_eq!(
        f.reasons,
        [format!(
            "stale: act log unreadable: {}",
            dir.join("log.jsonl").display()
        )]
    );
    assert_eq!(
        ready(&dir, None, None, 0.0).code,
        0,
        "ready reads no act log"
    );
    gap_parity(&mut tally, "log.jsonl is a directory", &dir, &f);
    // A rotated log that cannot be read is stale too; log.jsonl holds no act, so it is read.
    let rot = copy(tmp.path(), "pm-small", "rotated-dir")?;
    fs::create_dir(rot.join("log-20261020.jsonl"))?;
    let f = fresh(&rot, None, None, 0.0);
    assert_eq!(
        f.reasons,
        [format!(
            "stale: act log unreadable: {}",
            rot.join("log-20261020.jsonl").display()
        )]
    );
    gap_parity(&mut tally, "rotated log is a directory", &rot, &f);
    tally.finish();
    Ok(())
}

/// #12294: a positive int `config.fresh_gap_s` replaces the 3600 s gap; any other value falls back.
#[test]
fn fresh_config_gap_overrides_default() -> R {
    let tmp = tempfile::tempdir()?;
    let mut tally = Tally::new(
        "ledger_fresh::fresh_config_gap_overrides_default",
        &[GAP_WRITER],
    );
    // 09:40Z is 1786 s after the write: fresh under the default gap.
    let dir = copy(tmp.path(), "pm-small", "gap")?;
    act_at(&dir, "2026-10-21T09:40Z")?;
    assert_eq!(fresh(&dir, None, None, 0.0).code, 0);
    edit_state(&dir, |st| st["config"]["fresh_gap_s"] = json!(1200))?;
    let f = fresh(&dir, None, None, 0.0);
    assert_eq!(f.code, 1, "{f:?}");
    assert_eq!(
        f.reasons,
        [
            "stale: SESSION block 29 min older than the newest act 2026-10-21T09:40Z; written_at=2026-10-21T09:10Z"
        ]
    );
    gap_parity(&mut tally, "config gap 1200", &dir, &f);
    for bad in [
        json!("1200"),
        json!(0),
        json!(-60),
        json!(true),
        json!(1.5),
        Value::Null,
    ] {
        let shown = bad.to_string();
        edit_state(&dir, move |st| st["config"]["fresh_gap_s"] = bad)?;
        let f = fresh(&dir, None, None, 0.0);
        assert_eq!(f.code, 0, "fresh_gap_s={shown}: {f:?}");
        gap_parity(&mut tally, &format!("config gap {shown}"), &dir, &f);
    }
    tally.finish();
    Ok(())
}

/// #12294: `fresh` replays the `datg.py op_fresh` golden recorded at Architect
/// `78fc1e2888` (`tests/fixtures/fresh/golden.json`, the act-gap freeze; `datg.py`
/// is unchanged from there to `486272eaa7`). No python3 is needed.
#[test]
fn fresh_replays_the_act_gap_golden() -> R {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fresh/golden.json");
    let g: Value = serde_json::from_str(&fs::read_to_string(path)?)?;
    let now = g["now"].as_f64().ok_or("now")?;
    let (mut bad, mut ran) = (Vec::new(), 0);
    for c in g["cases"].as_array().ok_or("cases")? {
        let name = c["name"].as_str().ok_or("name")?;
        // `fresh` takes epoch seconds; an unparsable `--since` is the CLI's own error.
        let since = match c["since"].as_str() {
            None => None,
            Some("2026-12-02T22:30Z") => Some(1_796_250_600.0),
            Some(s) => match s.parse::<f64>() {
                Ok(v) => Some(v),
                Err(_) => continue,
            },
        };
        let t = tempfile::tempdir()?;
        for (rel, body) in c["files"].as_object().ok_or("files")? {
            let p = t.path().join(rel);
            fs::create_dir_all(p.parent().ok_or("parent")?)?;
            if body["dir"] == json!(true) {
                fs::create_dir_all(&p)?;
            } else {
                fs::write(&p, body.as_str().ok_or("text")?)?;
            }
        }
        let dir = t.path().join("proj/.trusty-mpm/datg");
        let f = fresh(&dir, since, c["max_age"].as_f64(), now);
        let want = &c["result"]["ok"];
        let code = want[0].as_i64().ok_or("code")?;
        let tmp = t.path().to_string_lossy().into_owned();
        let line = f.reasons[0].replace(&tmp, "{tmp}");
        ran += 1;
        // A code-2 line carries the loader's own text; `--max-age` prints Python's float.
        let check_line = code != 2 && c["max_age"].is_null();
        if i64::from(f.code) != code || (check_line && want[1] != json!(line)) {
            bad.push(format!("{name}: want {want}, got {} {line:?}", f.code));
        }
    }
    assert!(ran >= 40, "{ran} cases replayed");
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.join("\n")
    );
    Ok(())
}
