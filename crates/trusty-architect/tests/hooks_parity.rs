//! #12291 W3c-1: the per-turn hook goldens replay against the port.
//!
//! `fixtures/hooks/gen.py` ran the frozen `dash-footer-stop.py` and
//! `ilio-start.py` (W3c baseline `57cb71a473`, #12502; was `703709e56f`, #12291) on synthetic worlds: a hook
//! payload, a transcript, a dashboard store and an environment. Each case
//! here rebuilds the world, runs the port with the same stdin and
//! environment, and must match stdout and the exit code. `<W>` is the world
//! directory, `<REPO>` the script's checkout and `<CHAT>` the owner chat
//! prefix without its trailing space; the port gets a synthetic owner name.

mod golden_source;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::dashboard::pydb::{Kick, Options, footer_line};
use trusty_architect::hooks::{dash_footer_stop, ilio_start};

/// The synthetic owner the port runs as.
const OWNER: &str = "Ann";

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn env_map(case: &Value, w: &str) -> BTreeMap<String, String> {
    case["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("str").replace("<W>", w)))
        .collect()
}

fn write_world(case: &Value, w: &Path, chat: &str) {
    for (rel, text) in case["files"].as_object().expect("files") {
        let p = w.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text")).expect("write");
    }
    if let Some(t) = case["transcript"].as_str() {
        std::fs::write(w.join("t.jsonl"), t.replace("<CHAT>", chat)).expect("transcript");
    }
    if case["name"] == "transcript-bad-utf8" {
        let mut bytes =
            br#"{"type": "user", "message": {"role": "user", "content": "hi"}}"#.to_vec();
        bytes.extend_from_slice(b"\n\xff\xfe\n");
        bytes.extend_from_slice(
            br#"{"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "done"}]}}"#,
        );
        bytes.push(b'\n');
        std::fs::write(w.join("t.jsonl"), bytes).expect("bad utf8");
    }
}

fn no_kick() -> Kick {
    Arc::new(|| Err("the kick must not run here".into()))
}

/// Why: AC1 of #12034: the Stop hook replays with identical stdout and exit code.
/// What: every `footer` case of the golden, store tally and all.
/// Test: this test.
#[test]
fn dash_footer_stop_matches_python_goldens() {
    let g = golden();
    let chat = format!("[{OWNER} chat");
    let cases = g["footer"].as_array().expect("cases");
    assert!(cases.len() >= 50, "{} cases", cases.len());
    let mut bad = Vec::new();
    for case in cases {
        let dir = tempfile::tempdir().expect("tmp");
        let w = dir.path().to_string_lossy().into_owned();
        write_world(case, dir.path(), &chat);
        let vars = env_map(case, &w);
        let lookup = |k: &str| vars.get(k).cloned();
        let o = Options {
            checkout: dir.path().join("checkout"),
            cwd: dir.path().to_path_buf(),
            env: &lookup,
            clock: Arc::new(FakeClock::new(1_790_000_000.0)),
            datg: dir.path().join("no-datg"),
            kick: no_kick(),
            kick_timeout: Duration::from_secs(1),
        };
        let footer = || footer_line(&o);
        let ctx = dash_footer_stop::Context {
            env: &lookup,
            cwd: dir.path(),
            owner_name: OWNER,
            footer: &footer,
            cycle: None,
        };
        let stdin = case["stdin"].as_str().expect("stdin").replace("<W>", &w);
        let out = dash_footer_stop::run(stdin.as_bytes(), &ctx);
        let got = out.stdout.replace(&w, "<W>").replace(&chat, "<CHAT>");
        let want = case["stdout"].as_str().expect("stdout");
        if got != want || i64::from(out.exit) != case["exit"].as_i64().expect("exit") {
            bad.push(format!(
                "{}: got {got:?} exit {} ({:?}), want {want:?}",
                case["name"], out.exit, out.error
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: the SessionStart hook replays with identical stdout and exit code.
/// What: every `start` case of the golden.
/// Test: this test.
#[test]
fn ilio_start_matches_python_goldens() {
    let g = golden();
    let mut bad = Vec::new();
    for case in g["start"].as_array().expect("cases") {
        let dir = tempfile::tempdir().expect("tmp");
        let w = dir.path().to_string_lossy().into_owned();
        let checkout = dir.path().join("repo");
        let repo = checkout.to_string_lossy().into_owned();
        let vars = env_map(case, &w);
        let lookup = |k: &str| vars.get(k).cloned();
        let out = ilio_start::run(
            case["stdin"].as_str().expect("stdin").as_bytes(),
            &lookup,
            &checkout,
        );
        let got = out.stdout.replace(&repo, "<REPO>").replace(&w, "<W>");
        let want = case["stdout"].as_str().expect("stdout");
        if got != want || i64::from(out.exit) != case["exit"].as_i64().expect("exit") {
            bad.push(format!("{}: got {got:?}, want {want:?}", case["name"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the W3c baseline and both hook scripts.
/// Test: this test.
#[test]
fn hooks_golden_records_its_source() {
    let g = golden();
    // #12291: one golden baseline for both W3c slices; #12502 moved it to 57cb71a473.
    assert_eq!(
        g["source"]["commit"],
        "57cb71a473231f47a03d972ca6591353691d12b3"
    );
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in ["dash-footer-stop.py", "ilio-start.py", "dashboard-db.py"] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}
