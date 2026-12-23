//! #12298: `il::stamp` replays the golden recorded from the frozen Architect `datg.py` stamp code.
//!
//! Why: AC1 has `stamp` replay byte for byte before the Stop hook switches:
//! the new stamp, `stamp.json` and `log.jsonl` as written, the stderr note and
//! the exception a malformed transcript or stamp raises; `hook` (slice 3) logs
//! its warnings through `log_hook_warning`.
//! What: `tests/fixtures/stamp/gen.py` ran `_to_epoch`, `_read_json`,
//! `_stamp_path`, `turn_tools`, `log_hook_warning` and `stamp_turn` from the
//! Architect scripts at freeze `78fc1e288861491591234216a2dc5647ba689f47` on
//! SYNTHETIC files in a temp dir; each case lays the same files out, runs the
//! port and compares every recorded field, with the temp dir as `{tmp}`. An
//! `OSError` is compared by class only: its text names the writer's pid. The
//! verb stays refused from the CLI (Architect ruling (c)). No `python3` is needed.
//! Test: `stamp_golden_replays_against_the_port`, `stamp_golden_records_its_source`,
//! `stamp_write_failure_keeps_the_old_stamp_and_leaves_no_temp`,
//! `hook_warning_on_an_unwritable_log_is_silent`, `read_json_and_to_epoch_fail_soft_and_loud`,
//! `fresh_since_reads_the_time_as_to_epoch_does`, `stamp_is_still_refused_from_the_cli`.

mod golden_source;
mod il_support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use golden_source::source_problems;
use il_support::{fixture, project_with, run_at};
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::il::guards::PyErr;
use trusty_architect::il::stamp::{
    StampError, log_hook_warning, read_json, stamp_path, stamp_turn, to_epoch, turn_tools,
};
use trusty_architect::il::store::{Paths, Where, resolve};
use trusty_architect::il::{Ctx, Env, IlError, Json, Ledger, fresh};

type R = Result<(), Box<dyn std::error::Error>>;

const DATG: &str = "proj/.trusty-mpm/datg";

fn golden() -> Result<Value, Box<dyn std::error::Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stamp/golden.json");
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Writes a case's files under `tmp`: text, `{"hex": …}` bytes, or `{"dir": true}`.
fn lay_out(tmp: &Path, files: &Value) -> R {
    for (rel, body) in files.as_object().ok_or("files")? {
        let path = tmp.join(rel);
        fs::create_dir_all(path.parent().ok_or("parent")?)?;
        if body["dir"] == json!(true) {
            fs::create_dir_all(&path)?;
        } else if let Some(h) = body["hex"].as_str() {
            fs::write(&path, hex(h))?;
        } else {
            fs::write(&path, body.as_str().ok_or("text")?)?;
        }
    }
    Ok(())
}

/// The ledger directory as `gen.py` lists it.
fn listing(tmp: &Path) -> Value {
    let dir = tmp.join(DATG);
    let mut out = serde_json::Map::new();
    let mut names: Vec<_> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for n in names {
        let p = dir.join(&n);
        let v = if p.is_dir() {
            let mut sub: Vec<String> = fs::read_dir(&p)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            sub.sort();
            json!({ "dir": sub })
        } else {
            json!(String::from_utf8_lossy(&fs::read(&p).unwrap_or_default()))
        };
        out.insert(n, v);
    }
    Value::Object(out)
}

/// The temp dir, raw and resolved, written as `{tmp}`.
fn untmp(text: &str, tmp: &Path) -> String {
    let real = fs::canonicalize(tmp).unwrap_or_else(|_| tmp.to_path_buf());
    text.replace(&*real.to_string_lossy(), "{tmp}")
        .replace(&*tmp.to_string_lossy(), "{tmp}")
}

fn py_err(e: &PyErr) -> Value {
    json!({ "error": e.to_string() })
}

/// `{ok: compact json text}` or the error as `gen.py` writes it; an `OSError` by class only.
fn stamp_rec(r: &Result<Json, StampError>, tmp: &Path) -> Value {
    match r {
        Ok(v) => json!({ "ok": v.dump() }),
        Err(StampError::Py(e)) => py_err(e),
        Err(StampError::Il(IlError::Io { source, .. })) => {
            let class = match source.raw_os_error() {
                Some(21) => "IsADirectoryError",
                Some(13) => "PermissionError",
                _ => "OSError",
            };
            json!({ "error_class": class })
        }
        Err(StampError::Il(e)) => json!({ "error": untmp(&format!("datg.DatgError: {e}"), tmp) }),
        // #12298: only the bounded Stop hook's gate abandons; `stamp_turn` never does.
        Err(StampError::Abandoned) => json!({ "error": "abandoned" }),
    }
}

/// The golden's result, with an `OSError` cut to its class.
fn want_rec(v: &Value) -> Value {
    match v["error"].as_str() {
        Some(e) if e.contains("Error: [Errno ") => {
            json!({ "error_class": e.split(':').next().unwrap_or_default() })
        }
        _ => v.clone(),
    }
}

fn ledger_paths(tmp: &Path, session: &Value) -> Result<Paths, Box<dyn std::error::Error>> {
    let w = Where {
        project: tmp.join("proj"),
        env_session: session.as_str().map(str::to_owned),
        ..Where::default()
    };
    Ok(resolve(&w)?)
}

struct Check(Vec<String>);

impl Check {
    fn eq(&mut self, at: &str, want: &Value, got: &Value) {
        if want != got {
            self.0.push(format!("{at}: want {want} got {got}"));
        }
    }
}

/// #12298: every recorded call on every case equals the port's answer.
#[test]
fn stamp_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let now = g["now"].as_f64().ok_or("now")?;
    let mut bad = Check(Vec::new());
    for c in g["to_epoch"].as_array().ok_or("to_epoch")? {
        let text = c["text"].as_str().ok_or("text")?;
        let got = match to_epoch(text) {
            Ok(f) => json!({ "ok": f }),
            Err(e) => json!({ "error": format!("datg.DatgError: {e}") }),
        };
        bad.eq(&format!("to_epoch {text:?}"), &c["result"], &got);
    }
    for (group, run) in [
        ("read_json", 0),
        ("stamp_path", 1),
        ("turn_tools", 2),
        ("log_hook_warning", 3),
        ("stamp_turn", 4),
    ] {
        for c in g[group].as_array().ok_or("group")? {
            let name = format!("{group}.{}", c["name"].as_str().ok_or("name")?);
            let t = tempfile::tempdir()?;
            let tmp = t.path();
            lay_out(tmp, &c["files"])?;
            let clock = FakeClock::new(c["now"].as_f64().unwrap_or(now));
            let mut ctx = Ctx {
                clock: &clock,
                env_session: c["session"].as_str().unwrap_or_default().to_owned(),
                warnings: Vec::new(),
            };
            let result = match run {
                0 => json!({ "ok": read_json(&tmp.join(DATG).join("stamp.json")).dump() }),
                1 => {
                    let p = ledger_paths(tmp, &c["session"])?;
                    json!({ "ok": untmp(&stamp_path(&p).to_string_lossy(), tmp) })
                }
                2 => {
                    let tail = c["tail_bytes"].as_u64().ok_or("tail")?;
                    match turn_tools(&tmp.join("t.jsonl"), tail) {
                        Ok(None) => json!({ "ok": "null" }),
                        Ok(Some(tools)) => json!({ "ok": Json::Arr(tools).dump() }),
                        Err(e) => py_err(&e),
                    }
                }
                3 => {
                    let p = ledger_paths(tmp, &c["session"])?;
                    log_hook_warning(&p, &ctx, c["msg"].as_str().ok_or("msg")?);
                    json!({ "ok": null })
                }
                _ => {
                    let payload_text = c["payload"]
                        .to_string()
                        .replace("{tmp}", &tmp.to_string_lossy());
                    let payload = Json::parse(&payload_text)?;
                    let ledger = Ledger::new(ledger_paths(tmp, &c["session"])?);
                    stamp_rec(&stamp_turn(&ledger, &payload, &mut ctx), tmp)
                }
            };
            bad.eq(&format!("{name}.result"), &want_rec(&c["result"]), &result);
            let stderr: String = ctx
                .warnings
                .iter()
                .map(|w| format!("datg: {w}\n"))
                .collect();
            bad.eq(
                &format!("{name}.stderr"),
                &c["stderr"],
                &json!(untmp(&stderr, tmp)),
            );
            bad.eq(&format!("{name}.after"), &c["after"], &listing(tmp));
        }
    }
    assert!(
        bad.0.is_empty(),
        "{} mismatches:\n{}",
        bad.0.len(),
        bad.0.join("\n")
    );
    Ok(())
}

/// #12298: the golden names the freeze it was recorded from.
#[test]
fn stamp_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert_eq!(
        g["source"]["commit"],
        "78fc1e288861491591234216a2dc5647ba689f47"
    );
    Ok(())
}

fn edit_turn(tmp: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let t = tmp.join("t.jsonl");
    fs::write(
        &t,
        concat!(
            r#"{"type":"user","message":{"content":"go"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{}}]}}"#,
            "\n"
        ),
    )?;
    Ok(t)
}

/// #12298: a `stamp.json` replace that fails keeps the old stamp whole and leaves no temp file.
#[test]
fn stamp_write_failure_keeps_the_old_stamp_and_leaves_no_temp() -> R {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir()?;
    let paths = Paths::at(t.path().join("datg"));
    fs::create_dir_all(&paths.dir)?;
    fs::write(
        &paths.state,
        r#"{"code":"zq","v":3,"next":{},"goals":[],"items":[],"tasks":[]}"#,
    )?;
    let old = "{\"v\":3,\"stale_turns\":2,\"changed_epoch\":100}\n";
    fs::write(&paths.stamp, old)?;
    fs::write(&paths.lock, "")?;
    fs::write(&paths.log, "")?;
    let transcript = edit_turn(t.path())?;
    let payload = Json::parse(&json!({ "transcript_path": transcript }).to_string())?;
    fs::set_permissions(&paths.dir, fs::Permissions::from_mode(0o555))?;
    let clock = FakeClock::new(1_796_256_000.0);
    let mut ctx = Ctx {
        clock: &clock,
        env_session: String::new(),
        warnings: Vec::new(),
    };
    let got = stamp_turn(&Ledger::new(paths.clone()), &payload, &mut ctx);
    fs::set_permissions(&paths.dir, fs::Permissions::from_mode(0o755))?;
    assert!(
        matches!(got, Err(StampError::Il(IlError::Io { .. }))),
        "{got:?}"
    );
    assert_eq!(fs::read_to_string(&paths.stamp)?, old);
    let mut names: Vec<String> = fs::read_dir(&paths.dir)?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [".lock", "log.jsonl", "stamp.json", "state.json"],
        "no stamp.json.tmp.<pid> is left"
    );
    // The log line lands before the stamp write, as in the Python.
    assert!(fs::read_to_string(&paths.log)?.contains("\"n\":3"));
    Ok(())
}

/// #12298: `log_hook_warning` swallows an unwritable log: no panic, no error, nothing written.
#[test]
fn hook_warning_on_an_unwritable_log_is_silent() -> R {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir()?;
    let paths = Paths::at(t.path().join("datg"));
    fs::create_dir_all(&paths.dir)?;
    fs::write(&paths.log, "old\n")?;
    fs::set_permissions(&paths.log, fs::Permissions::from_mode(0o444))?;
    let clock = FakeClock::new(1_796_256_000.0);
    let ctx = Ctx {
        clock: &clock,
        env_session: "pm-a".into(),
        warnings: Vec::new(),
    };
    log_hook_warning(&paths, &ctx, "DATG: warn");
    fs::set_permissions(&paths.log, fs::Permissions::from_mode(0o644))?;
    assert_eq!(fs::read_to_string(&paths.log)?, "old\n");
    assert!(ctx.warnings.is_empty());
    Ok(())
}

/// #12298: `read_json` is `{}` for every unreadable shape, and `to_epoch` refuses a bad time.
#[test]
fn read_json_and_to_epoch_fail_soft_and_loud() -> R {
    let t = tempfile::tempdir()?;
    let cases: BTreeMap<&str, &[u8]> = [
        ("bad-utf8", &b"{\"v\":\xff}"[..]),
        ("not-json", b"{\"v\":"),
        ("array", b"[1]"),
    ]
    .into_iter()
    .collect();
    for (name, bytes) in cases {
        let p = t.path().join(name);
        fs::write(&p, bytes)?;
        assert_eq!(read_json(&p).dump(), "{}", "{name}");
    }
    assert_eq!(read_json(&t.path().join("missing")).dump(), "{}");
    let e = to_epoch("2026-13-01T00:00Z").err().ok_or("accepted")?;
    assert_eq!(
        e.to_string(),
        "bad time '2026-13-01T00:00Z'; use ISO YYYY-MM-DDTHH:MMZ or epoch seconds"
    );
    Ok(())
}

/// #12298: `fresh --since` reads its time through `_to_epoch`, so a lower-case
/// `t`/`z` or Unicode digits parse as they do in the Python (the old reader refused them).
#[test]
fn fresh_since_reads_the_time_as_to_epoch_does() -> R {
    let t = tempfile::tempdir()?;
    let paths = Paths::at(t.path().to_path_buf());
    fs::write(
        &paths.state,
        r#"{"code":"zq","v":4,"next":{},"goals":[],"items":[],"tasks":[],"session":{"written_at":"2026-11-20T10:00Z","written_epoch":1000}}"#,
    )?;
    for since in ["2026-11-20t10:00z", "１０００"] {
        assert_eq!(
            fresh(&paths, Some(since), None, 0.0),
            (
                1,
                "stale: state changed after the last write; written_at=2026-11-20T10:00Z"
                    .to_owned()
            ),
            "{since}"
        );
    }
    assert_eq!(fresh(&paths, Some("９９９"), None, 0.0).0, 0);
    Ok(())
}

/// #12298: ruling (c) keeps the verb unwired; the CLI still refuses `stamp` with exit 2 and no stdout.
#[test]
fn stamp_is_still_refused_from_the_cli() -> R {
    let tmp = tempfile::tempdir()?;
    let project = project_with(tmp.path(), &fixture("base_datg"));
    let p = project.to_str().ok_or("path")?;
    let out = run_at(
        &["datg", "--project", p, "stamp"],
        "{}",
        &Env::bare(tmp.path()),
        1_795_900_000,
    );
    assert_eq!((out.code, out.stdout.as_str()), (2, ""));
    assert!(
        out.stderr
            .contains("stamp is not ported to trusty-architect-il"),
        "{}",
        out.stderr
    );
    Ok(())
}
