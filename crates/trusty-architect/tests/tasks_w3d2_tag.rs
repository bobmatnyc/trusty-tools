//! Parity of the `task_tag.py` remainder with the frozen script (#12293).
//!
//! Expected values were printed by Python 3 running the Architect's script
//! on synthetic inputs: `tests/fixtures/tasks_w3d2/gen_tag.py`.

use std::path::Path;

use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::shadow::ShadowRoot;
use trusty_architect::tasks::track::tag_pulse::{Parsed, Pulse, has_task, parse_pulse, strip_tags};
use trusty_architect::tasks::track::tag_relay::{Relay, main, mode, relay_check};

fn fixture() -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tasks_w3d2/tag.json");
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn opt(v: &Option<String>) -> Json {
    v.as_ref().map_or(Json::Null, |s| s.as_str().into())
}

fn pulse_json(p: &Pulse) -> Json {
    Json::Obj(vec![
        ("kind".into(), p.kind.into()),
        ("id".into(), p.id.as_str().into()),
        ("stamp".into(), opt(&p.stamp)),
        ("done".into(), opt(&p.done)),
        ("est".into(), opt(&p.est)),
        ("remaining".into(), opt(&p.remaining)),
        ("pct".into(), p.pct.map_or(Json::Null, Json::Int)),
        ("line".into(), p.line.as_str().into()),
    ])
}

#[test]
fn tag_pulse_matches_python() {
    let f = fixture();
    for c in f.arr("pulse") {
        let c = c.as_arr().expect("case");
        let text = c[0].as_str().expect("text");
        let (kind, tag) = match parse_pulse(text) {
            Parsed::None => ("none", Json::Null),
            Parsed::Reject(r) => ("reject", r.into()),
            Parsed::Ok(p) => ("ok", pulse_json(&p)),
        };
        assert_eq!(Json::from(kind), c[1], "{text:?}");
        assert_eq!(tag, c[2], "{text:?}");
    }
    for c in f.arr("loose") {
        let c = c.as_arr().expect("case");
        let text = c[0].as_str().expect("text");
        assert_eq!(Json::Bool(has_task(text)), c[1], "{text:?}");
    }
    for c in f.arr("strip") {
        let c = c.as_arr().expect("case");
        let text = c[0].as_str().expect("text");
        assert_eq!(Json::Str(strip_tags(text)), c[1], "{text:?}");
    }
}

#[test]
fn tag_relay_matches_python() {
    let f = fixture();
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    for c in f.arr("relay") {
        let c = c.as_arr().expect("case");
        let r = c[1].as_arr().expect("relay");
        let relay = Relay {
            text: r[0].as_str().expect("text"),
            kind: r[1].as_str().expect("kind"),
            urgent: r[2] == Json::Bool(true),
            no_task: r[3] == Json::Bool(true),
            session: r[4].as_str().expect("session"),
            // The generator's synthetic owner name.
            owner: "Owner",
        };
        let got = relay_check(
            &relay,
            c[0].as_str().expect("mode"),
            &shadow,
            1_795_176_000.0,
        );
        assert_eq!(got.log_error, None);
        let want = c[2].as_arr().expect("want");
        assert_eq!(Json::Int(i64::from(got.code)), want[0], "{r:?}");
        assert_eq!(Json::Str(got.msg), want[1], "{r:?}");
    }
    let log = std::fs::read_to_string(shadow.task_compliance()).expect("log");
    let lines: Vec<String> = log
        .lines()
        .map(|l| l.replace("\"ts\": \"2026-11-20T12:00:00Z\"", "\"ts\": \"<TS>\""))
        .collect();
    let want: Vec<String> = f
        .arr("log")
        .iter()
        .map(|l| l.as_str().expect("l").to_owned())
        .collect();
    assert_eq!(lines, want);
    // The mode: override, then the environment, then the checkout's file.
    let checkout = tmp.path();
    assert_eq!(mode(None, None, checkout), "warn");
    std::fs::create_dir_all(checkout.join("local")).expect("mkdir");
    std::fs::write(checkout.join("local/task-mode"), " refuse\n").expect("mode");
    assert_eq!(mode(None, None, checkout), "refuse");
    assert_eq!(mode(None, Some("warn"), checkout), "warn");
    assert_eq!(mode(Some("bogus"), Some("nope"), checkout), "refuse");
    let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let no_env = |_: &str| -> Option<String> { None };
    let (err, code) = main(
        &args(&["relay-check", "--kind", "task-assign", "go"]),
        &no_env,
        checkout,
        &shadow,
        0.0,
    );
    assert_eq!(
        (err.starts_with("REFUSED: "), code),
        (true, 3),
        "refusal exits 3"
    );
    assert_eq!(
        main(
            &args(&["has-tag", "Task: T93"]),
            &no_env,
            checkout,
            &shadow,
            0.0
        )
        .1,
        0
    );
    assert_eq!(
        main(&args(&["has-tag", "none"]), &no_env, checkout, &shadow, 0.0).1,
        1
    );
    assert_eq!(
        main(&args(&["bogus"]), &no_env, checkout, &shadow, 0.0).1,
        2
    );
    let names: Vec<String> = std::fs::read_dir(tmp.path())
        .expect("read")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "local")
        .collect();
    assert_eq!(
        names,
        vec!["shadow".to_owned()],
        "writes only under shadow/"
    );
}

#[test]
fn tag_relay_log_failure_is_reported() {
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    // A file where the trial store's directory goes: the append fails.
    std::fs::write(shadow.dir(), "").expect("blocker");
    let relay = Relay {
        text: "go",
        kind: "task-assign",
        ..Relay::default()
    };
    let got = relay_check(&relay, "refuse", &shadow, 0.0);
    assert_eq!(got.code, 1, "the verdict does not depend on the log");
    assert!(
        got.log_error.is_some(),
        "the script dropped the line silently"
    );
}

#[test]
fn tag_voice_marker_needs_the_owner_name() {
    // #12471: the marker is `[<owner_name> via Codex`; no name marks nothing.
    use trusty_architect::tasks::track::tag_relay::is_voice;
    assert!(is_voice("x [Owner via Codex 09:00] go", "Owner"));
    assert!(!is_voice("[Other via Codex] go", "Owner"));
    assert!(!is_voice("[Owner Name via Codex] go", "Owner"));
    assert!(!is_voice("[ via Codex] go", ""));
    // A config that does not load exits 1, which still lets the relay send.
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(tmp.path().join("local")).expect("mkdir");
    std::fs::write(tmp.path().join("local/architect.json"), "{not json").expect("cfg");
    let args: Vec<String> = ["relay-check", "--kind", "task-assign", "go"]
        .map(str::to_owned)
        .to_vec();
    let (err, code) = main(&args, &|_| None, tmp.path(), &shadow, 0.0);
    assert_eq!(code, 1, "{err}");
    assert!(err.starts_with("task_tag: architect_config: "), "{err}");
}
