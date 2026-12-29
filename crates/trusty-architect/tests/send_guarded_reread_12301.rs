//! #12301: `send_guarded` re-reads the box and the turn state just before
//! the first key, as the prototype's `rc_send_cmd` does (#12301).
//!
//! Why: the usage probe acted on its first reading and typed `/usage` even
//! when a draft or a running turn appeared after it, which overwrites a
//! typed draft. The Architect ruled (2026-12-15 22:40Z) that the Rust ports
//! the re-read.
//! What: each directory under `tests/fixtures/send_guarded_reread_12301/`
//! holds a `gen.py` and the `golden.json` it wrote from the Python at
//! Architect commit 3422ecff70 (the pattern of `tests/fixtures/usage_probe_12301`).
//! Its fake tmux draws an idle box on the first reads and a draft, or a
//! running turn, on `rc_send_cmd`'s re-read. [`probe::run`] runs over the
//! same fake and must give the golden's exit code, stdout, stderr, tmux argv
//! and ledger: exit 1, `SKIP send: <reason>`, no `send-keys`.
//! Regenerate: `python3 -I <case>/gen.py <architect checkout>`.
//! Test: `probe_matches_python_at_3422ecff_when_the_box_changes_before_the_first_key`
//! fails against pre-fix main, which typed `/usage`.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::poller::steps::usage::probe::{self, Probe, ProbeArgs, probe_tmux};
use trusty_architect::poller::steps::usage::{UsagePaths, UtcTime};

// #12153: stubs go through the crate's one ETXTBSY-safe writer.
mod exec_stub;
// #14264: the recorded fakes predate the copy-mode prefix.
mod copy_mode_stub;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The Architect commit the goldens were recorded at.
const PIN: &str = "3422ecff70b657b4796d5970f8b4a751b064106e";

const CASES: [&str; 2] = [
    "probe_skip_draft_appears_before_first_key",
    "probe_skip_turn_appears_before_first_key",
];

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn case_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/send_guarded_reread_12301")
        .join(name)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().map(|x| s(x).to_owned()).collect())
        .unwrap_or_default()
}

/// `(code, stdout, stderr, calls, ledger)` of one run.
type Ran = (i64, String, String, Vec<Vec<String>>, Option<String>);

/// Runs [`probe::run`] over the golden's own fake tmux, input and clock.
/// The argv drops the port's two extra tokens, as `parity_usage_probe.rs`
/// does: a leading `-u` (#11543) and the `--` after `send-keys -l`.
fn run_case(input: &Value) -> TestResult<Ran> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let (bin, state) = (root.join("bin"), root.join("tmux"));
    fs::create_dir_all(&bin)?;
    fs::create_dir_all(&state)?;
    let fake = s(&input["fake_tmux"]).replace("__DIR__", &state.to_string_lossy());
    exec_stub::write_executable(&bin.join("tmux"), copy_mode_stub::under_copy_mode(&fake))?;
    fs::write(state.join("mode"), s(&input["mode"]))?;
    fs::write(state.join("input"), s(&input["input"]))?;
    let env_map: Vec<(String, String)> = input["env"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), s(v).to_owned()))
                .collect()
        })
        .unwrap_or_default();
    let env = move |k: &str| env_map.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let paths = UsagePaths {
        ledger: root.join("ledger.jsonl"),
        cache: root.join("cache.json"),
        claude_json: root.join("claude.json"),
        probe_script: root.join("probe.sh"),
        probe_log: root.join("inbox/usage-probe.log"),
    };
    let tmux = probe_tmux(&env, bin.join("tmux"));
    let clock = FakeClock::new(UtcTime::parse_iso(s(&input["now"]))?.timestamp());
    let p = Probe {
        tmux: &tmux,
        clock: &clock,
        env: &env,
        paths: &paths,
    };
    let args =
        ProbeArgs::parse("usage-probe.sh", &strings(&input["argv"])).map_err(|o| o.stderr)?;
    let out = probe::run(&args, &p);
    let log = state.join("log");
    let calls = if log.exists() {
        fs::read_to_string(log)?
            .lines()
            .map(|l| {
                let mut c: Vec<String> = l.split('\u{1f}').map(str::to_owned).collect();
                c.pop();
                if c.first().map(String::as_str) == Some("-u") {
                    c.remove(0);
                }
                if let Some(i) = c.iter().position(|a| a == "-l")
                    && c.get(i + 1).map(String::as_str) == Some("--")
                {
                    c.remove(i + 1);
                }
                c
            })
            .collect()
    } else {
        Vec::new()
    };
    let ledger = fs::read_to_string(&paths.ledger).ok();
    Ok((i64::from(out.code), out.stdout, out.stderr, calls, ledger))
}

/// #12301: a draft, or a running turn, that appears between the probe's own
/// check and the first key: the Python skips with exit 1 and sends no key;
/// the port must match it byte for byte.
#[test]
fn probe_matches_python_at_3422ecff_when_the_box_changes_before_the_first_key() -> TestResult {
    for name in CASES {
        let dir = case_dir(name);
        assert!(
            fs::read_to_string(dir.join("gen.py"))?.contains(PIN),
            "{name}: gen.py names the pin"
        );
        let golden: Value = serde_json::from_str(&fs::read_to_string(dir.join("golden.json"))?)?;
        assert_eq!(s(&golden["source"]["commit"]), PIN, "{name}: pin");
        let want = &golden["python"];
        let (code, stdout, stderr, calls, ledger) = run_case(&golden["input"])?;
        assert!(
            calls
                .iter()
                .all(|c| c.first().map(String::as_str) != Some("send-keys")),
            "{name}: no key may be sent: {calls:?}"
        );
        assert_eq!(Some(code), want["code"].as_i64(), "{name}: code");
        assert_eq!(stdout, s(&want["stdout"]), "{name}: stdout");
        assert_eq!(stderr, s(&want["stderr"]), "{name}: stderr");
        let want_calls: Vec<Vec<String>> = want["calls"]
            .as_array()
            .map(|a| a.iter().map(strings).collect())
            .unwrap_or_default();
        assert_eq!(calls, want_calls, "{name}: calls");
        assert_eq!(ledger.as_deref(), want["ledger"].as_str(), "{name}: ledger");
    }
    Ok(())
}
