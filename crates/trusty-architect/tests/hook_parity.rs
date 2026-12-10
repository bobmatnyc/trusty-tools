//! #12298: `il::hook` replays the golden recorded from the frozen Architect `datg.py hook`.
//!
//! Why: AC1 has `hook` replay byte for byte before the Stop and SessionStart
//! hooks switch: the printed document, the stderr note, the ledger files left
//! behind and the missed-task lines, on every event and every malformed input.
//! What: `tests/fixtures/hook/gen.py` ran `datg.run_hook` from the Architect
//! scripts at freeze `78fc1e288861491591234216a2dc5647ba689f47` on SYNTHETIC
//! ledgers in a temp dir at a fixed clock; each case lays the same files out,
//! runs [`run_hook`] with the case's environment and compares every recorded
//! field, with the temp dir as `{tmp}` and the checkout as `{checkout}`. The
//! freeze read the ambient task mode from `$TASK_TAG_MODE`; the port reads
//! `[pm] task_ref_mode` (#12897), so a case's `task_ref_mode` is written to
//! tm's `config.toml` here. No `python3` is needed.
//! Test: `hook_golden_replays_against_the_port`, `hook_golden_records_its_source`.

mod golden_source;

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use golden_source::source_problems;
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::il::hook::{HOOK_LOCK_WAIT, HookEnv, run_hook};
use trusty_architect::install_paths::config_dir;

type R = Result<(), Box<dyn std::error::Error>>;

const DATG: &str = "proj/.trusty-mpm/datg";

fn golden() -> Result<Value, Box<dyn std::error::Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hook/golden.json");
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

/// Writes a case's files under `tmp`: text, or `{"dir": true}`.
fn lay_out(tmp: &Path, files: &Value) -> R {
    for (rel, body) in files.as_object().ok_or("files")? {
        let path = tmp.join(rel);
        fs::create_dir_all(path.parent().ok_or("parent")?)?;
        if body["dir"] == json!(true) {
            fs::create_dir_all(&path)?;
        } else {
            fs::write(&path, body.as_str().ok_or("text")?)?;
        }
    }
    Ok(())
}

/// The ledger directory as `gen.py` lists it.
fn listing(tmp: &Path) -> Value {
    let names = |d: &Path| -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let dir = tmp.join(DATG);
    let mut out = serde_json::Map::new();
    for n in names(&dir) {
        let p = dir.join(&n);
        let v = if p.is_dir() {
            json!({ "dir": names(&p) })
        } else {
            json!(String::from_utf8_lossy(&fs::read(&p).unwrap_or_default()))
        };
        out.insert(n, v);
    }
    Value::Object(out)
}

/// `dir`, resolved then raw, written as `label`.
fn label(text: &str, dir: &Path, label: &str) -> String {
    let real = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    text.replace(&*real.to_string_lossy(), label)
        .replace(&*dir.to_string_lossy(), label)
}

/// One case's recorded fields, from the port.
fn replay(c: &Value, now: f64) -> Result<Value, Box<dyn std::error::Error>> {
    let t = tempfile::tempdir()?;
    let tmp = t.path();
    let ck = tempfile::tempdir()?;
    let checkout = ck.path();
    lay_out(tmp, &c["files"])?;
    let home = tmp.join("home");
    if let Some(mode) = c["task_ref_mode"].as_str() {
        let config = config_dir(&home, &|_: &str| None)?.path;
        let mpm = config.join(".trusty-mpm");
        fs::create_dir_all(&mpm)?;
        fs::write(
            mpm.join("config.toml"),
            format!("[pm]\ntask_ref_mode = \"{mode}\"\n"),
        )?;
    }
    let tmp_s = tmp.to_string_lossy().into_owned();
    let mut vars: Vec<(String, String)> = c["env"]
        .as_object()
        .ok_or("env")?
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v.as_str().unwrap_or_default().replace("{tmp}", &tmp_s),
            )
        })
        .collect();
    vars.push(("HOME".into(), home.to_string_lossy().into_owned()));
    let env = move |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let cwd: PathBuf = c["cwd"]
        .as_str()
        .map_or_else(|| tmp.to_path_buf(), |d| tmp.join(d));
    let clock = FakeClock::new(now);
    // Each missed task token as `[kind, reason, who]`, as `gen.py`'s stub records it.
    let misses = RefCell::new(Vec::new());
    let on_miss = |kind: &str, reason: &str, who: &str| {
        misses.borrow_mut().push(json!([kind, reason, who]));
    };
    let hx = HookEnv {
        env: &env,
        cwd: &cwd,
        checkout,
        clock: &clock,
        pane_session: &|_| None,
        owner_name: "<OWNER>",
        lock_wait: HOOK_LOCK_WAIT,
        on_task_miss: &on_miss,
    };
    let stdin = c["stdin"].as_str().ok_or("stdin")?.replace("{tmp}", &tmp_s);
    let out = run_hook(&stdin, &hx);
    let fill = |s: &str| label(&label(s, checkout, "{checkout}"), tmp, "{tmp}");
    Ok(json!({
        "stdout": fill(&out.stdout),
        "stderr": fill(&out.stderr),
        "after": listing(tmp),
        "misses": Value::Array(misses.take()),
    }))
}

/// #12298: every recorded field of every case equals the port's answer.
#[test]
fn hook_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let now = g["now"].as_f64().ok_or("now")?;
    let mut bad = Vec::new();
    let cases = g["cases"].as_array().ok_or("cases")?;
    for c in cases {
        let name = c["name"].as_str().ok_or("name")?;
        let got = replay(c, now)?;
        for field in ["stdout", "stderr", "after", "misses"] {
            if c[field] != got[field] {
                bad.push(format!(
                    "{name}.{field}:\n want {}\n  got {}",
                    c[field], got[field]
                ));
            }
        }
    }
    assert!(cases.len() >= 50, "{} cases", cases.len());
    assert!(
        bad.is_empty(),
        "{} mismatches:\n{}",
        bad.len(),
        bad.join("\n")
    );
    Ok(())
}

/// #12298: the golden names the freeze it was recorded from.
#[test]
fn hook_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert_eq!(
        g["source"]["commit"],
        "78fc1e288861491591234216a2dc5647ba689f47"
    );
    Ok(())
}
