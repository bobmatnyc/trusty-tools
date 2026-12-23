//! #12298: the `il::guards` port replays the golden recorded from the frozen Architect `datg_guards.py`.
//!
//! Why: `datg_guards.py`'s contract is the lines and verdicts it returns, the
//! exception text it raises, and the `guards.jsonl` line shadow mode writes;
//! the port must keep every one.
//! What: `tests/fixtures/guards/gen.py` ran the frozen script on SYNTHETIC
//! ledgers (`state.json`, `log.jsonl`), CLAUDE.md import chains and owner
//! rulings, from the Architect scripts at freeze
//! `a0c198320b5f20b01194ef8771a703a51ccd77e0` (2026-12-07). Each case is
//! rebuilt here in a temp dir with `{tmp}` replaced by it, and every recorded
//! call is run against the port and compared, the `guards.jsonl` text included.
//! The frozen copy matches card and goal ids with hex digits only, so
//! `Task: xx-T1n` is "no card" here. No `python3` is needed.
//! Test: `guards_golden_replays_against_the_port`, `guards_golden_records_its_source`.
#![cfg(unix)]

mod golden_source;

use std::path::{Path, PathBuf};

use golden_source::source_problems;
use serde_json::{Value, json};
use trusty_architect::il::guards::{self, PyErr, delivery, policy};
use trusty_architect::il::{Json, Paths};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// Every golden case, in `gen.py` order (#12298).
const CASES: [&str; 48] = [
    "card-hex-id-passes",
    "card-base34-id-with-n-refused-shadow",
    "card-base34-id-with-n-refused-enforce",
    "card-done-task-shadow",
    "card-other-goal-enforce",
    "card-unknown-task",
    "card-stamp-passes",
    "card-word-after-id",
    "card-uppercase-hex",
    "card-no-goal-allows",
    "card-base34-goal-not-seen",
    "card-guards-file-unwritable",
    "card-config-not-object",
    "card-code-missing",
    "card-non-object-task",
    "card-unicode-session",
    "policy-conflicts-and-imports",
    "policy-no-current-ruling",
    "policy-until-future-and-unparsed",
    "policy-capped-at-eight",
    "policy-ruling-without-id",
    "policy-roots-are-directories",
    "policy-items-not-list",
    "supersession-flags",
    "supersession-unhashable-link",
    "supersession-successor-source-text",
    "idle-ready-at-threshold",
    "idle-ready-below-threshold",
    "idle-ready-held-or-staffed",
    "idle-written-not-int",
    "idle-goal-ranks-sorted",
    "repair-displacing-delivery",
    "repair-prefix-word-counts",
    "repair-loop-and-malformed-log",
    "repair-loop-broken-by-delivery",
    "repair-loop-log-unreadable",
    "goal-rank-missing",
    "goal-rank-mixed-types",
    "session-not-object",
    "evidence-gaps",
    "evidence-null-outcome",
    "delivery-gaps",
    "state-malformed-names-enforce",
    "state-malformed-shadow",
    "state-unreadable",
    "state-missing",
    "state-not-object",
    "state-config-list",
];

/// The frozen blobs the golden must name (`git rev-parse <commit>:scripts/<name>`).
const BLOBS: [(&str, &str); 4] = [
    ("datg_guards.py", "1756514c7ee59b634a507a9b74dd0dc40da4181a"),
    ("datg_store.py", "47f9cd833c7eb21eb36ca3d54c22f95b845f1905"),
    ("datg_task.py", "5efeb91229907e04a8cd42095cbff6d78f6b0302"),
    ("task_tag.py", "cecf5a0671cf8eb9e88dca28a9a49063d9de4d9e"),
];

fn golden() -> Result<Value, E> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/guards/golden.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}

fn text<'a>(v: &'a Value, what: &str) -> Result<&'a str, E> {
    v.as_str()
        .ok_or_else(|| format!("golden: {what} is not a string").into())
}

/// Writes the case's files (`{tmp}` in a file's text is the temp dir) and directories under `tmp`.
fn lay_out(case: &Value, tmp: &Path, tmp_text: &str) -> R {
    std::fs::create_dir_all(tmp.join("home"))?;
    for (rel, body) in case["files"].as_object().ok_or("files")? {
        let path = tmp.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, text(body, "file text")?.replace("{tmp}", tmp_text))?;
    }
    for d in case["dirs"].as_array().ok_or("dirs")? {
        std::fs::create_dir_all(tmp.join(text(d, "dir")?))?;
    }
    Ok(())
}

/// `{"ok": value}` or `{"error": "<Type>: <message>"}`, as `gen.py` records a call.
fn wrap<T>(r: Result<T, PyErr>, ok: impl FnOnce(T) -> Value) -> Value {
    match r {
        Ok(v) => json!({ "ok": ok(v) }),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

/// Gap pairs as `[json.dumps(id), message]`.
fn gaps(v: Vec<(Json, String)>) -> Value {
    Value::Array(
        v.into_iter()
            .map(|(t, m)| json!([t.dump_spaced(), m]))
            .collect(),
    )
}

/// `[(kind, obj)]` from the case's `closed` JSON text, key order kept.
fn closed_of(case: &Value) -> Result<Vec<(String, Json)>, E> {
    let Json::Arr(items) = Json::parse(text(&case["closed"], "closed")?)? else {
        return Err("closed is not a list".into());
    };
    let mut out = Vec::new();
    for item in items {
        match item {
            Json::Arr(mut pair) if pair.len() == 2 => {
                let o = pair.remove(1);
                let kind = pair[0].as_str().ok_or("closed kind")?.to_owned();
                out.push((kind, o));
            }
            _ => return Err("closed item is not a pair".into()),
        }
    }
    Ok(out)
}

#[test]
fn guards_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let names: Vec<&str> = g["cases"]
        .as_array()
        .ok_or("cases")?
        .iter()
        .map(|c| text(&c["name"], "name"))
        .collect::<Result<_, _>>()?;
    assert_eq!(names, CASES, "the golden's case set changed");
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for case in g["cases"].as_array().ok_or("cases")? {
        let name = text(&case["name"], "name")?;
        let dir = tempfile::tempdir()?;
        let tmp: PathBuf = dir.path().to_path_buf();
        let tmp_text = tmp.to_str().ok_or("temp path is not UTF-8")?.to_owned();
        lay_out(case, &tmp, &tmp_text)?;
        let fix = |s: &str| s.replace(&tmp_text, "{tmp}");
        let lines =
            |v: Vec<String>| Value::Array(v.iter().map(|s| Value::String(fix(s))).collect());
        let project = format!("{tmp_text}/proj");
        let paths = Paths::at(PathBuf::from(&project).join(".trusty-mpm/datg"));
        let home = text(&case["env"]["HOME"], "HOME")?.replace("{tmp}", &tmp_text);
        let session = case["env"]["DATG_SESSION"].as_str().unwrap_or("");
        let now = case["now_us"].as_i64().ok_or("now_us")? as f64 / 1_000_000.0;
        let check = |key: &str, got: Value| {
            assert_eq!(got, case[key], "case {name}: {key}");
        };
        check("raw_guard_mode", json!(guards::raw_guard_mode(&paths)));
        let st = std::fs::read_to_string(&paths.state)
            .ok()
            .and_then(|t| Json::parse(&t).ok())
            .filter(|st| matches!(st, Json::Obj(_)));
        check("st_is_object", json!(st.is_some()));
        let Some(st) = st else {
            continue;
        };
        let prompt = text(&case["prompt"], "prompt")?;
        let goal = text(&case["goal"], "goal")?;
        check(
            "policy_flags",
            wrap(policy::policy_flags(&project, &st, now, Some(&home)), lines),
        );
        check(
            "supersession_flags",
            wrap(policy::supersession_flags(&st), lines),
        );
        let records = guards::read_log(&paths.log);
        check(
            "delivery_flags",
            wrap(delivery::delivery_flags(&st, &records, now), lines),
        );
        check(
            "guard_lines",
            lines(guards::guard_lines(&project, &paths, &st, Some(&home), now)),
        );
        check(
            "card_check",
            wrap(guards::card_check(&st, prompt, goal), |s| json!(s)),
        );
        check(
            "dispatch_card",
            wrap(
                guards::dispatch_card(&paths, &st, prompt, session, now),
                |(d, m)| json!([d.as_str(), m]),
            ),
        );
        let written = paths.dir.join("guards.jsonl");
        let written = written
            .is_file()
            .then(|| std::fs::read_to_string(&written))
            .transpose()?;
        check("guards_jsonl", json!(written));
        let mut closed = closed_of(case)?;
        check("evidence_gaps", wrap(guards::evidence_gaps(&closed), gaps));
        check(
            "delivery_gaps",
            json!({ "ok": gaps(delivery::delivery_gaps(&mut closed)) }),
        );
        let after = Json::Arr(
            closed
                .into_iter()
                .map(|(k, o)| Json::Arr(vec![Json::Str(k), o]))
                .collect(),
        );
        check("closed_after", json!(after.dump_spaced()));
    }
    Ok(())
}

/// Why: the golden is a parity target only when it names the frozen scripts it ran (#12285).
/// What: the `source` record is a freeze in `FREEZES`, and every script the recording loaded
/// is at its frozen blob: `datg_guards.py` @ `ab76d5d5a0` (2026-11-15), `datg_task.py` @
/// `ab76d5d5a0` (stable; `DELIVERY`), `task_tag.py` @ `7d867e01f7` (2026-11-12, loaded by
/// `datg_task`), and the CHANGING `datg_store.py` @ `57cb71a473` (2026-12-03; `ID_RE`,
/// `now_iso`, `parse_ts`, `paths`, `read_log`), whose `ID_RE` is already base 34 while
/// `datg_guards.py` matches card ids as hex.
#[test]
fn guards_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for (script, blob) in BLOBS {
        assert_eq!(
            g["source"]["scripts"][script].as_str(),
            Some(blob),
            "{script} is not recorded at its frozen blob"
        );
    }
    Ok(())
}
