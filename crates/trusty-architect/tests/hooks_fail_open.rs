//! #12291 W3c-1: the per-turn hooks' error arms and departures.
//!
//! Both scripts fail open: an error prints nothing and exits 0, so a broken
//! hook never blocks a turn (AC2 of #12034). The port keeps that and names
//! the error in `Outcome::error`, so a failure is never read as a pass with
//! nothing to report. The port also writes nothing, on any arm.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use trusty_architect::FakeClock;
use trusty_architect::dashboard::pydb::{FooterLineError, Kick, Options, footer_line};
use trusty_architect::hooks::dash_footer_stop::{Context, MISSING, STALE, run};
use trusty_architect::hooks::transcript::{last_assistant_text, last_prompt};
use trusty_architect::hooks::{HookError, Outcome, ilio_start};

const FOOTER: &str = "Dashboard: [local](http://127.0.0.1:7890/) \u{2014} 1 decisions, 0 blockers";
const USER: &str = r#"{"type": "user", "message": {"role": "user", "content": "hi"}}"#;

fn reply(text: &str) -> String {
    serde_json::json!({"type": "assistant", "message": {"role": "assistant",
        "content": [{"type": "text", "text": text}]}})
    .to_string()
}

fn transcript(dir: &Path, lines: &[&str]) -> String {
    let p = dir.join("t.jsonl");
    std::fs::write(&p, lines.join("\n") + "\n").expect("write");
    p.to_string_lossy().into_owned()
}

fn stop_with(
    dir: &Path,
    stdin: &str,
    owner: &str,
    footer: &dyn Fn() -> Result<String, FooterLineError>,
) -> Outcome {
    let env = |_: &str| None;
    let ctx = Context {
        env: &env,
        cwd: dir,
        owner_name: owner,
        footer,
        cycle: None,
    };
    run(stdin.as_bytes(), &ctx)
}

fn stop(dir: &Path, stdin: &str) -> Outcome {
    stop_with(dir, stdin, "Ann", &|| Ok(FOOTER.to_owned()))
}

fn payload(path: &str) -> String {
    serde_json::json!({ "transcript_path": path }).to_string()
}

/// One error arm: its name, the stdin, and the error it must report.
type Case = (&'static str, Vec<u8>, fn(&HookError) -> bool);

fn assert_fail_open(out: &Outcome, name: &str) -> HookError {
    assert_eq!(out.stdout, "", "{name}: printed on an error arm");
    assert_eq!(out.exit, 0, "{name}: blocked on an error arm");
    out.error
        .clone()
        .unwrap_or_else(|| panic!("{name}: error arm reported no error"))
}

/// Why: AC2 of #12034: malformed input never blocks, and the failure is named.
/// What: one run per error branch of `dash-footer-stop`, each checked for no
/// output, exit 0 and the matching [`HookError`].
/// Test: this test.
#[test]
fn every_error_arm_prints_nothing_and_exits_zero() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let good = transcript(d, &[USER, &reply("done")]);
    let cases: Vec<Case> = vec![
        ("stdin not utf-8", b"\xff{}".to_vec(), |e| {
            matches!(e, HookError::InputEncoding)
        }),
        ("stdin not json", b"{nope".to_vec(), |e| {
            matches!(e, HookError::InputJson(_))
        }),
        ("stdin empty", Vec::new(), |e| {
            matches!(e, HookError::InputJson(_))
        }),
        ("stdin a list", b"[1]".to_vec(), |e| {
            matches!(e, HookError::InputShape("list"))
        }),
        ("no path", b"{}".to_vec(), |e| {
            matches!(e, HookError::TranscriptPath)
        }),
        (
            "path a number",
            br#"{"transcript_path": 0}"#.to_vec(),
            |e| matches!(e, HookError::TranscriptPath),
        ),
        ("path null", br#"{"transcript_path": null}"#.to_vec(), |e| {
            matches!(e, HookError::TranscriptPath)
        }),
        ("missing file", payload("none.jsonl").into_bytes(), |e| {
            matches!(e, HookError::Read { .. })
        }),
        ("a directory", payload(".").into_bytes(), |e| {
            matches!(e, HookError::Read { .. })
        }),
    ];
    for (name, stdin, want) in cases {
        let env = |_: &str| None;
        let footer = || Ok(FOOTER.to_owned());
        let ctx = Context {
            env: &env,
            cwd: d,
            owner_name: "Ann",
            footer: &footer,
            cycle: None,
        };
        let e = assert_fail_open(&run(&stdin, &ctx), name);
        assert!(want(&e), "{name}: {e:?}");
    }
    // The footer source failing, on both the missing and the stale path.
    let broken = || {
        Err(FooterLineError(
            "dashboard-db: store root not readable".into(),
        ))
    };
    let e = assert_fail_open(&stop_with(d, &payload(&good), "Ann", &broken), "footer");
    assert!(matches!(e, HookError::Footer(_)), "{e:?}");
    let stale = transcript(d, &[USER, &reply(&format!("x\n{FOOTER}"))]);
    let e = assert_fail_open(&stop_with(d, &payload(&stale), "Ann", &broken), "stale");
    assert!(matches!(e, HookError::Footer(_)), "{e:?}");
}

/// Why: the transcript arms raise exactly where the script raises; a skipped
/// line there would turn a fail-open into a block.
/// What: each malformed shape through `run` and through the two readers.
/// Test: this test.
#[test]
fn transcript_reads_raise_where_the_script_raises() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let done = reply("done");
    let shapes: [(&str, Vec<&str>); 6] = [
        ("bad json line", vec![USER, &done, "not json"]),
        ("list line", vec![USER, &done, "[1]"]),
        ("null line", vec![USER, &done, "null"]),
        (
            "content int",
            vec![USER, r#"{"type": "assistant", "message": {"content": 5}}"#],
        ),
        (
            "text not str",
            vec![
                USER,
                r#"{"type": "assistant", "message": {"content": [{"type": "text", "text": 5}]}}"#,
            ],
        ),
        (
            "prompt message a list",
            vec![r#"{"type": "user", "message": ["x"]}"#, &done],
        ),
    ];
    for (name, lines) in shapes {
        let p = transcript(d, &lines);
        let e = assert_fail_open(&stop(d, &payload(&p)), name);
        assert!(matches!(e, HookError::Record { .. }), "{name}: {e:?}");
    }
    let p = d.join("bad.jsonl");
    std::fs::write(&p, b"\xff\n").expect("write");
    assert!(matches!(
        last_assistant_text(&p),
        Err(HookError::Encoding(_))
    ));
    assert!(matches!(last_prompt(&p), Err(HookError::Encoding(_))));
    // `last_prompt` skips a line that is not JSON; `last_assistant_text` does not.
    let p = transcript(
        d,
        &[r#"{"type": "user", "message": {"content": "q"}}"#, "nope"],
    );
    assert_eq!(last_prompt(Path::new(&p)).expect("skips"), "q");
    assert!(last_assistant_text(Path::new(&p)).is_err());
    let p = transcript(
        d,
        &[r#"{"type": "user", "message": {"content": [{"type": "text", "text": null}]}}"#],
    );
    assert!(matches!(
        last_prompt(Path::new(&p)),
        Err(HookError::Record { .. })
    ));
}

/// Why: the owner's name is config, never a literal (#12291 departure). With
/// none configured the turn is exempt: `owner_unset_fails_permissive_with_one_warning`.
/// What: a chat-post reply passes for the matching owner, and is blocked for
/// another owner.
/// Test: this test.
#[test]
fn chat_exemption_needs_an_owner_name() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let post = r#"{"type": "user", "message": {"content": "[Zed chat main 09:00Z] status?"}}"#;
    let p = transcript(d, &[post, &reply("all fine")]);
    let ok = || Ok(FOOTER.to_owned());
    let out = stop_with(d, &payload(&p), "Zed", &ok);
    assert_eq!((out.stdout.as_str(), out.error), ("", None));
    for owner in ["Ann", "Zedd"] {
        let out = stop_with(d, &payload(&p), owner, &ok);
        assert!(out.error.is_none(), "{owner:?}: {:?}", out.error);
        let v: serde_json::Value = serde_json::from_str(&out.stdout).expect("block json");
        assert_eq!(v["decision"], "block");
        assert_eq!(v["reason"], format!("{MISSING}{FOOTER}"));
    }
}

/// Why: owner ruling (#12291): a guard with no owner name configured fails
/// permissive; the Stop hook must not force a second turn it cannot judge.
/// What: with `owner_name` empty (or blank), a reply missing its footer, a
/// chat post and an unreadable transcript all pass with no output, exit 0,
/// no error, and exactly one warning line naming the missing setting.
/// Test: this test.
#[test]
fn owner_unset_fails_permissive_with_one_warning() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let post = r#"{"type": "user", "message": {"content": "[Zed chat main 09:00Z] status?"}}"#;
    let missing = transcript(d, &[USER, &reply("all fine")]);
    let chat = d.join("chat.jsonl");
    std::fs::write(&chat, format!("{post}\n{}\n", reply("ok"))).expect("write");
    let chat = chat.to_string_lossy().into_owned();
    let ok = || Ok(FOOTER.to_owned());
    for owner in ["", "  "] {
        for (name, p) in [
            ("missing", &missing),
            ("chat", &chat),
            ("absent", &"none.jsonl".to_owned()),
        ] {
            let out = stop_with(d, &payload(p), owner, &ok);
            assert_eq!(
                out.stdout, "",
                "{owner:?} {name}: blocked with no owner configured"
            );
            assert_eq!(out.exit, 0, "{owner:?} {name}");
            assert!(out.error.is_none(), "{owner:?} {name}: {:?}", out.error);
            let w = out.warning.as_deref().unwrap_or_default();
            assert_eq!(w.lines().count(), 1, "{owner:?} {name}: {w:?}");
            assert!(
                w.contains("owner_name") && w.contains("ARCHITECT_OWNER_NAME"),
                "{w:?}"
            );
        }
    }
    // A configured owner carries no warning; the flag pass-throughs carry none either.
    let out = stop_with(d, &payload(&missing), "Ann", &ok);
    assert!(
        out.warning.is_none() && out.stdout.contains("block"),
        "{out:?}"
    );
    let out = stop_with(d, r#"{"stop_hook_active": true}"#, "", &ok);
    assert_eq!((out.stdout.as_str(), out.warning), ("", None));
}

fn tree(root: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let p = e.path();
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            out.insert(format!("{} {len}", p.display()));
            if p.is_dir() {
                stack.push(p);
            }
        }
    }
    out
}

fn no_kick() -> Kick {
    Arc::new(|| Err("the kick must not run here".into()))
}

/// Why: until the flip the port writes nothing and sends nothing; the store
/// footer is read, never stamped.
/// What: a block and a stale run against a real store through
/// [`footer_line`], and an absent store: the tree is unchanged after each,
/// and the absent store is a named footer error with no output.
/// Test: this test (`footer_line_error_fails_open_without_output` arm included).
#[test]
fn footer_line_error_fails_open_without_output() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    std::fs::create_dir_all(d.join("store/items")).expect("mkdir");
    std::fs::write(
        d.join("store/items/D01.json"),
        r#"{"kind": "question", "status": "open", "version": 1}"#,
    )
    .expect("item");
    let p = transcript(d, &[USER, &reply("done")]);
    let s = d.join("s.jsonl");
    std::fs::write(&s, format!("{USER}\n{}\n", reply(&format!("x\n{FOOTER}7")))).expect("write");
    let s = s.to_string_lossy().into_owned();
    for (root, want_ok) in [("store", true), ("absent", false)] {
        let root = d.join(root).to_string_lossy().into_owned();
        let lookup = |k: &str| (k == "DASHBOARD_ROOT").then(|| root.clone());
        let o = Options {
            checkout: d.join("checkout"),
            cwd: d.to_path_buf(),
            env: &lookup,
            clock: Arc::new(FakeClock::new(1_790_000_000.0)),
            datg: d.join("no-datg"),
            kick: no_kick(),
            kick_timeout: Duration::from_secs(1),
        };
        let footer = || footer_line(&o);
        let before = tree(d);
        for (path, head) in [(&p, MISSING), (&s, STALE)] {
            let ctx = Context {
                env: &lookup,
                cwd: d,
                owner_name: "Ann",
                footer: &footer,
                cycle: None,
            };
            let out = run(payload(path).as_bytes(), &ctx);
            if want_ok {
                assert!(out.error.is_none(), "{:?}", out.error);
                let v: serde_json::Value = serde_json::from_str(&out.stdout).expect("json");
                assert_eq!(v["reason"], format!("{head}{FOOTER}"));
            } else {
                let e = assert_fail_open(&out, "absent store");
                assert!(
                    matches!(&e, HookError::Footer(m) if m.contains("store root not readable")),
                    "{e:?}"
                );
            }
        }
        assert_eq!(before, tree(d), "a hook run changed the tree");
    }
}

/// Why: the SessionStart hook fails open too.
/// What: each error branch of `ilio-start`: no output, exit 0, the error named.
/// Test: this test.
#[test]
fn ilio_start_error_arms_print_nothing() {
    let env = |_: &str| None;
    let repo = Path::new("/nonexistent/repo");
    for (stdin, name) in [
        (&b"\xff"[..], "not utf-8"),
        (b"{nope", "not json"),
        (b" ", "whitespace"),
        (b"[]", "a list"),
        (b"\"x\"", "a string"),
    ] {
        let out = ilio_start::run(stdin, &env, repo);
        assert_fail_open(&out, name);
    }
    let out = ilio_start::run(b"", &env, repo);
    assert!(out.error.is_none() && out.stdout.contains("/nonexistent/repo/local/il"));
}

// ---- #12291 W3c-2 -------------------------------------------------------------------------------

const LEDGER: &str = r#"{"code": "aq", "v": 1, "next": {"T": 2}, "goals": [], "items": [], "tasks": [{"id": "aq-T01", "goal": "", "title": "t", "status": "running", "pct": 0}], "session": {}}"#;
const POLL: &str = r#"{"type": "user", "message": {"content": "[poll 10:00Z] wake"}}"#;

/// One IL Stop world: a ledger, a transcript ending in prose after a poll, a shadow dir.
fn stop_world(d: &Path) -> (String, std::path::PathBuf) {
    let led = d.join("il/.trusty-mpm/datg");
    std::fs::create_dir_all(&led).expect("mkdir");
    std::fs::write(led.join("state.json"), LEDGER).expect("ledger");
    let p = transcript(d, &[POLL, &reply("prose only")]);
    let body = serde_json::json!({ "transcript_path": p, "session_id": "s1" }).to_string();
    (body, d.join("shadow"))
}

fn run_stop(d: &Path, stdin: &[u8], shadow: &Path, extra: &[(&str, &str)]) -> Outcome {
    let project = d.join("il").to_string_lossy().into_owned();
    let env = |k: &str| {
        extra
            .iter()
            .find(|(x, _)| *x == k)
            .map(|(_, v)| (*v).to_owned())
            .or_else(|| (k == "ILIO_PROJECT").then(|| project.clone()))
    };
    let apply = |_: &str| Err("ledger locked".to_owned());
    let ctx = trusty_architect::hooks::ilio_stop::Context {
        env: &env,
        cwd: d,
        checkout: &d.join("checkout"),
        dir: shadow,
        now: 1_790_000_000.5,
        pane_session: &|_| None,
        apply: &apply,
    };
    trusty_architect::hooks::ilio_stop::run(stdin, &ctx)
}

/// Why: AC2 of #12034 for the IL Stop hook: malformed input never blocks, and
/// a failed write never leaves a block reported with its count unrecorded.
/// What: each error branch of `ilio-stop`: no output, exit 0, the error
/// named, and the reject counter not advanced.
/// Test: this test.
#[test]
fn ilio_stop_error_arms_fail_open() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let (good, shadow) = stop_world(d);
    let inputs: Vec<Case> = vec![
        ("not utf-8", b"\xff".to_vec(), |e| {
            matches!(e, HookError::InputEncoding)
        }),
        ("not json", b"{nope".to_vec(), |e| {
            matches!(e, HookError::InputJson(_))
        }),
        ("a list", b"[1]".to_vec(), |e| {
            matches!(e, HookError::InputShape("list"))
        }),
        ("no path", b"{}".to_vec(), |e| {
            matches!(e, HookError::TranscriptPath)
        }),
        (
            "path a number",
            br#"{"transcript_path": 3}"#.to_vec(),
            |e| matches!(e, HookError::TranscriptPath),
        ),
        ("missing file", payload("none.jsonl").into_bytes(), |e| {
            matches!(e, HookError::Read { .. })
        }),
    ];
    for (name, stdin, want) in inputs {
        let e = assert_fail_open(&run_stop(d, &stdin, &shadow, &[]), name);
        assert!(want(&e), "{name}: {e:?}");
    }
    // The ledger missing, then malformed.
    let other = tempfile::tempdir().expect("tmp");
    let p = transcript(other.path(), &[POLL, &reply("prose")]);
    let e = assert_fail_open(
        &run_stop(other.path(), payload(&p).as_bytes(), &shadow, &[]),
        "no ledger",
    );
    assert!(matches!(e, HookError::Ledger(_)), "{e:?}");
    // A bad limit raises before the counter is written.
    let e = assert_fail_open(
        &run_stop(d, good.as_bytes(), &shadow, &[("ILIO_MAX_REJECTS", "two")]),
        "bad limit",
    );
    assert!(
        matches!(&e, HookError::Raised(m) if m.starts_with("ValueError")),
        "{e:?}"
    );
    assert!(
        !shadow.join("stop-rejects.json").exists(),
        "counter advanced on a raise"
    );
    // The metrics row cannot be written: the shadow is a file.
    let blocked = d.join("shadow-file");
    std::fs::write(&blocked, "x").expect("file");
    let e = assert_fail_open(&run_stop(d, good.as_bytes(), &blocked, &[]), "record");
    assert!(matches!(e, HookError::Write { .. }), "{e:?}");
    // The counter cannot be written: no block is reported for an uncounted reject.
    let sd = d.join("shadow-dir");
    std::fs::create_dir_all(sd.join("stop-rejects.json")).expect("dir");
    let e = assert_fail_open(&run_stop(d, good.as_bytes(), &sd, &[]), "counter");
    assert!(matches!(e, HookError::Write { .. }), "{e:?}");
    // The pass log cannot be written at the limit.
    let sp = d.join("shadow-pass");
    std::fs::create_dir_all(sp.join("stop-pass.log")).expect("dir");
    let e = assert_fail_open(
        &run_stop(d, good.as_bytes(), &sp, &[("ILIO_MAX_REJECTS", "0")]),
        "pass log",
    );
    assert!(matches!(e, HookError::Write { .. }), "{e:?}");
    // The happy path blocks once and counts it; the apply failure is a warning, not an error.
    let out = run_stop(d, good.as_bytes(), &shadow, &[]);
    assert!(
        out.error.is_none() && out.stdout.contains("NO-BLOCK"),
        "{out:?}"
    );
    let counted = std::fs::read_to_string(shadow.join("stop-rejects.json")).expect("counter");
    assert_eq!(counted, r#"{"s1:0": 1}"#);
    let valid = reply("x\n```il\ntask: aq-T01\ndone: d\npct: 5\nnext: n\n```");
    let p = transcript(d, &[USER, &valid]);
    let out = run_stop(d, payload(&p).as_bytes(), &shadow, &[]);
    assert_eq!((out.stdout.as_str(), out.error.as_ref()), ("", None));
    assert_eq!(
        out.warning.as_deref(),
        Some("ilio-stop: apply failed: ledger locked")
    );
}

/// Sources whose pending read (and optional signal failure) is set by the
/// test; every other source is quiet.
struct Quiet(
    Result<String, trusty_architect::hooks::py::PyErr>,
    std::cell::Cell<usize>,
    Option<trusty_architect::hooks::py::PyErr>,
);

impl trusty_architect::hooks::pending_output::Sources for Quiet {
    fn record_signal(&self, _: f64) -> Result<(), trusty_architect::hooks::py::PyErr> {
        Ok(())
    }
    fn sync_signal(&self, _: f64) -> Result<(), trusty_architect::hooks::py::PyErr> {
        self.1.set(self.1.get() + 1);
        self.2.clone().map_or(Ok(()), Err)
    }
    fn pending(&self) -> Result<String, trusty_architect::hooks::py::PyErr> {
        self.0.clone()
    }
    fn effective(&self, _: f64) -> Result<(String, String), trusty_architect::hooks::py::PyErr> {
        Ok((String::new(), String::new()))
    }
    fn level(&self) -> Result<String, trusty_architect::hooks::py::PyErr> {
        Ok("pm".into())
    }
    // #13855: the secondary user's level source.
    fn user_level(&self, _: &str) -> Result<String, trusty_architect::hooks::py::PyErr> {
        Ok("pm".into())
    }
    fn inject_block(&self, _: f64) -> Result<String, trusty_architect::hooks::py::PyErr> {
        Ok(String::new())
    }
    fn resolve_names(&self, _: &str) -> Result<String, trusty_architect::hooks::py::PyErr> {
        Ok(String::new())
    }
    fn intake(&self) -> Result<String, trusty_architect::hooks::py::PyErr> {
        Ok(String::new())
    }
    fn remind_ready(&self) -> Result<bool, trusty_architect::hooks::py::PyErr> {
        Ok(false)
    }
    fn remind_ack(
        &self,
        _: &str,
        _: f64,
    ) -> Result<(Vec<String>, Vec<String>), trusty_architect::hooks::py::PyErr> {
        Ok((Vec::new(), Vec::new()))
    }
    fn remind_footer(&self, _: f64) -> Result<Option<String>, trusty_architect::hooks::py::PyErr> {
        Ok(None)
    }
    fn stalled_line(&self) -> Result<String, trusty_architect::hooks::py::PyErr> {
        Ok(String::new())
    }
    fn unasked_line(&self) -> Result<String, trusty_architect::hooks::py::PyErr> {
        Ok(String::new())
    }
    fn tick(&self, _: f64) -> Result<(), trusty_architect::hooks::py::PyErr> {
        Ok(())
    }
}

/// Why: the pending hook never blocks a tool call; an unguarded raise prints
/// nothing and is named, and it leaves the state file untouched.
/// What: a `KeyError` from the pending read and an item missing `id`: no
/// output, exit 0, the raise named, no state file; malformed stdin runs as
/// `{}`; a subagent reads no source.
/// Test: this test.
#[test]
fn pending_output_error_arms() {
    use trusty_architect::hooks::pending_output::{Context as PCtx, run as prun};
    use trusty_architect::hooks::py::PyErr;
    let dir = tempfile::tempdir().expect("tmp");
    let state = dir.path().join("state.json");
    let ctx = PCtx {
        state_path: &state,
        now: 1_790_000_000.5,
        owner_name: "",
    };
    let ptu = br#"{"hook_event_name": "PostToolUse", "session_id": "s1"}"#;
    for src in [
        Quiet(Err(PyErr::new("KeyError", "id")), Default::default(), None),
        Quiet(
            Ok(r#"[{"kind": "x", "at": 1}]"#.into()),
            Default::default(),
            None,
        ),
    ] {
        let e = assert_fail_open(&prun(ptu, &src, &ctx), "raise");
        assert!(
            matches!(&e, HookError::Raised(m) if m.starts_with("KeyError")),
            "{e:?}"
        );
        assert!(!state.exists(), "a raise wrote the state file");
    }
    let src = Quiet(Ok("[]".into()), Default::default(), None);
    let out = prun(b"\xff not json", &src, &ctx);
    assert!(
        // #12291: the bundled label.
        out.error.is_none() && out.stdout.contains("TECH LEVEL: pm"),
        "{out:?}"
    );
    let src = Quiet(Ok("[]".into()), Default::default(), None);
    let out = prun(br#"{"agent_id": "a"}"#, &src, &ctx);
    assert_eq!((out.stdout.as_str(), src.1.get()), ("", 0));
}

/// Why: the script writes its stderr lines before an unguarded raise, so the
/// port must keep them on the error path too (#12291 critic finding).
/// What: the signal write fails, then the pending read raises a `KeyError`:
/// no stdout, exit 0, the raise named, and the signal line still in
/// `Outcome::warning`.
/// Test: this test.
#[test]
fn pending_output_stderr_survives_a_raise() {
    use trusty_architect::hooks::pending_output::{Context as PCtx, run as prun};
    use trusty_architect::hooks::py::PyErr;
    let dir = tempfile::tempdir().expect("tmp");
    let state = dir.path().join("state.json");
    let ctx = PCtx {
        state_path: &state,
        now: 1_790_000_000.5,
        owner_name: "",
    };
    let src = Quiet(
        Err(PyErr::new("KeyError", "id")),
        Default::default(),
        Some(PyErr::new("PermissionError", "denied")),
    );
    let ptu = br#"{"hook_event_name": "PostToolUse", "session_id": "s1"}"#;
    let out = prun(ptu, &src, &ctx);
    let e = assert_fail_open(&out, "signal then raise");
    assert!(
        matches!(&e, HookError::Raised(m) if m.starts_with("KeyError")),
        "{e:?}"
    );
    assert_eq!(
        out.warning.as_deref(),
        Some("owner signal not recorded: PermissionError('denied')")
    );
}

/// Why: the script prints `ilio-stop: apply failed` before the reject counter
/// write raises, so the port must keep that line on the error path
/// (#12291 critic finding).
/// What: an ORDER-only block whose apply fails, then a counter path that is a
/// directory: no stdout, exit 0, a `Write` error, and the apply line still in
/// `Outcome::warning`.
/// Test: this test.
#[test]
fn ilio_stop_apply_warning_survives_a_raise() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let (_, _) = stop_world(d);
    let order = reply("x\n```il\ntask: aq-T01\npct: 20\ndone: ported\nnext: more\n```");
    let p = transcript(d, &[USER, &order]);
    let body = serde_json::json!({ "transcript_path": p, "session_id": "s1" }).to_string();
    let sd = d.join("shadow-dir");
    std::fs::create_dir_all(sd.join("stop-rejects.json")).expect("dir");
    let out = run_stop(d, body.as_bytes(), &sd, &[]);
    let e = assert_fail_open(&out, "apply then counter");
    assert!(matches!(e, HookError::Write { .. }), "{e:?}");
    assert_eq!(
        out.warning.as_deref(),
        Some("ilio-stop: apply failed: ledger locked")
    );
}
