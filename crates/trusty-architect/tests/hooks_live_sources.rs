//! #12291 W3c-5: `pending-hook-dedupe` on the live sources
//! (`ARCHITECT_HOOKS_SOURCES=live`).
//!
//! Each golden case of `fixtures/hooks/golden_w3c5.json` (recorded by
//! `gen_w3c5.py` from the real sibling modules on a synthetic checkout) is
//! replayed through `hooks::cli::run` in a fresh temp checkout: stdout must be
//! the script's byte for byte, the script's stderr lines must appear in
//! order, every live file must be left as it was, and the dedupe state must
//! land in the shadow. The error arms check one stderr line per failing
//! source and no state advance on an empty stdout. The binary smoke runs the
//! built entry with and without the knob. Owner `Ann`; ids are `aq-` ids.
//! #12291: the golden's `technical_level.py` is the bundled copy
//! (`bundled_source`); with no transcript folder the port drops the intake
//! line ([`NO_FOLDER_LINE`]).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::hooks::cli::{self, Deps, Printed, shadow_dir};
use trusty_architect::hooks::live_writes::SystemEffects;

const OWNER: &str = "Ann";
const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-hooks");
const KNOB: &str = "ARCHITECT_HOOKS_SOURCES";
const LIVE_PREFIX: &str = "hooks: live: ";
const RAISED: &str = "trusty-architect-hooks: pending-hook-dedupe: raised: ";

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks/golden_w3c5.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn case<'a>(g: &'a Value, name: &str) -> &'a Value {
    g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no case {name}"))
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// One synthetic checkout: the temp dir, its canonical path, and the
/// transcript folder name `instructions_intake.project_dir` derives from it.
struct World {
    _dir: tempfile::TempDir,
    w: PathBuf,
    ws: String,
    proj: String,
}

impl World {
    fn sub(&self, t: &str) -> String {
        t.replace("<PROJ>", &self.proj)
            .replace("<W>", &self.ws)
            .replace("<OWNER>", OWNER)
            // #13477: the frozen pm_cursor.py named `pm_intake.py`; the port names the Rust binary.
            .replace(
                "ack with pm_intake.py ack <id>",
                "ack with trusty-architect-inbox ack <id>",
            )
            .replace(
                "`pm_intake.py push-due --mark`",
                "`trusty-architect-inbox push-due --mark`",
            )
    }
}

/// Writes `ARCHITECT.md` and every file the case recorded.
fn world(c: &Value) -> World {
    let dir = tempfile::tempdir().expect("tmp");
    let w = dir.path().canonicalize().expect("canonical");
    let ws = w.to_string_lossy().into_owned();
    let proj = ws.replace(['/', '.'], "-");
    let wd = World {
        _dir: dir,
        w,
        ws,
        proj,
    };
    std::fs::write(wd.w.join("ARCHITECT.md"), "synthetic\n").expect("marker");
    for (rel, text) in c["files"].as_object().expect("files") {
        let p = wd.w.join(wd.sub(rel));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, wd.sub(text.as_str().expect("text"))).expect("write");
    }
    wd
}

/// The case's environment plus the owner, the knob and a home in the world.
fn vars(c: &Value, wd: &World, knob: Option<&str>) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = c["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, x)| (k.clone(), wd.sub(&s(x))))
        .collect();
    v.push(("ARCHITECT_OWNER_NAME".into(), OWNER.into()));
    v.push(("HOME".into(), wd.ws.clone()));
    if let Some(k) = knob {
        v.push((KNOB.into(), k.into()));
    }
    v
}

fn run_step(wd: &World, vars: &[(String, String)], d: &Value, now: f64) -> Printed {
    let env = |k: &str| vars.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
    let deps = Deps {
        env: &env,
        cwd: &wd.w,
        checkout: Some(&wd.w),
        clock: Arc::new(FakeClock::new(now)),
        pane_session: &|_| None,
        effects: &SystemEffects,
    };
    cli::run(
        &["pending-hook-dedupe".to_owned()],
        d.to_string().as_bytes(),
        &deps,
    )
}

/// `json.dumps`' `ensure_ascii`: the golden keeps non-ASCII text as is, the
/// hook prints each such UTF-16 unit as a backslash, `u` and four hex digits.
fn ascii_escaped(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        let mut units = [0u16; 2];
        for u in c.encode_utf16(&mut units) {
            out.push('\\');
            out.push_str(&format!("u{u:04x}"));
        }
    }
    out
}

/// #13300: the frozen `pm_cursor._line` had no origin tag; the port starts
/// each PM line with `[pm]`. A PM line is a JSON-escaped line that opens with
/// a 12-hex message id and a space; every one in these cases is a plain PM
/// row (no MCP or owner-panel row), whose other fields render unchanged.
fn tag_pm_lines(t: &str) -> String {
    t.split("\\n")
        .map(|l| {
            let b = l.as_bytes();
            let id = b.len() > 12
                && b[..12]
                    .iter()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
                && b[12] == b' ';
            if id {
                format!("[pm] {l}")
            } else {
                l.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\\n")
}

/// #12291: the one named difference from the checkout's script: with no
/// transcript folder the port prints no intake line, as the bundled
/// `pending_hook_dedupe.py` (no intake step) prints none. The golden's
/// JSON-escaped `\n<line>` is dropped; the stderr warning stays.
const NO_FOLDER_LINE: &str =
    "\\nINSTRUCTIONS INTAKE: check failed (IntakeError: transcript folder not found: ";

fn without_no_folder_intake(stdout: &str) -> String {
    let Some(at) = stdout.find(NO_FOLDER_LINE) else {
        return stdout.to_owned();
    };
    let rest = &stdout[at + NO_FOLDER_LINE.len()..];
    let end = [rest.find("\\n"), rest.find("\"}}")]
        .into_iter()
        .flatten()
        .min()
        .expect("the line ends");
    format!("{}{}", &stdout[..at], &rest[end..])
}

fn expected_stdout(wd: &World, step: &Value) -> String {
    // The two edits commute (`the_two_golden_edits_commute`).
    let golden = without_no_folder_intake(&s(&step["stdout"]));
    let out = ascii_escaped(&tag_pm_lines(&wd.sub(&golden)));
    if out.is_empty() { out } else { out + "\n" }
}

/// The script's own stderr lines: the Rust ones minus the live-source
/// diagnostics and the binary's swallowed-raise line.
fn script_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|l| !l.starts_with(LIVE_PREFIX) && !l.starts_with(RAISED))
        .collect()
}

/// Every recorded file, as the live checkout holds it after the run.
fn assert_live_untouched(c: &Value, wd: &World, name: &str) {
    for (rel, text) in c["files"].as_object().expect("files") {
        let p = wd.w.join(wd.sub(rel));
        let now = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{name}: {rel}: {e}"));
        assert_eq!(
            now,
            wd.sub(text.as_str().expect("text")),
            "{name}: live {rel} written"
        );
    }
    assert!(
        !wd.w.join("inbox/pending-hook-state.json").exists(),
        "{name}: live dedupe state written"
    );
}

/// One entry of a checkout snapshot.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Dir,
    File(Vec<u8>),
    Link(PathBuf),
}

/// Every path under `root` (relative) with its bytes, except the shadow
/// subtree `local/shadow`, the one place the hook may write, and the bare
/// `local` directory entry the shadow may create.
fn snapshot(root: &Path) -> std::collections::BTreeMap<PathBuf, Entry> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Entry>) {
        for e in std::fs::read_dir(dir).expect("read_dir") {
            let p = e.expect("entry").path();
            let rel = p.strip_prefix(root).expect("rel").to_path_buf();
            if rel.starts_with("local/shadow") {
                continue;
            }
            let meta = std::fs::symlink_metadata(&p).expect("meta");
            if meta.file_type().is_symlink() {
                out.insert(rel, Entry::Link(std::fs::read_link(&p).expect("link")));
            } else if meta.is_dir() {
                // `local` may be made as the shadow's parent; walk it anyway.
                if rel != Path::new("local") {
                    out.insert(rel, Entry::Dir);
                }
                walk(root, &p, out);
            } else {
                out.insert(rel, Entry::File(std::fs::read(&p).expect("bytes")));
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Why: live sources mode must write nothing outside the shadow, in any
/// file of the checkout, not only the files the cases name (W3c-5 review).
/// What: every golden case, every step, through `cli::run` with the knob;
/// the whole checkout (every path and its bytes, `HOME` included, the
/// shadow excluded) is snapshotted before and compared after. The run must
/// have written the shadow at least once, so the check is not vacuous.
/// Test: this test.
#[test]
fn live_sources_leave_the_whole_checkout_byte_identical() {
    let g = golden();
    let mut shadow_written = false;
    for c in g["cases"].as_array().expect("cases") {
        let name = s(&c["name"]);
        let wd = world(c);
        let vars = vars(c, &wd, Some("live"));
        let before = snapshot(&wd.w);
        for step in c["steps"].as_array().expect("steps") {
            let now = step["now"].as_f64().expect("now");
            run_step(&wd, &vars, &step["d"], now);
        }
        let after = snapshot(&wd.w);
        for (rel, entry) in &after {
            assert_eq!(
                before.get(rel),
                Some(entry),
                "{name}: {} written",
                rel.display()
            );
        }
        for rel in before.keys() {
            assert!(after.contains_key(rel), "{name}: {} removed", rel.display());
        }
        shadow_written |= shadow_dir(&wd.w)
            .read_dir()
            .is_ok_and(|mut d| d.next().is_some());
    }
    assert!(shadow_written, "no case wrote the shadow");
}

/// Why: the live sources are a drop-in only if every line the script
/// prints, and every stderr line it writes, comes out the same.
/// What: every golden case, every step on its own clock, through
/// `cli::run` with the knob set; stdout byte for byte, the script's stderr
/// lines in order, a raise named by its type, live files untouched.
/// Test: this test.
#[test]
fn live_sources_match_python_goldens() {
    let g = golden();
    for c in g["cases"].as_array().expect("cases") {
        let name = s(&c["name"]);
        let wd = world(c);
        let vars = vars(c, &wd, Some("live"));
        for (i, step) in c["steps"].as_array().expect("steps").iter().enumerate() {
            let now = step["now"].as_f64().expect("now");
            let out = run_step(&wd, &vars, &step["d"], now);
            assert_eq!(
                out.stdout,
                expected_stdout(&wd, step),
                "{name} step {i}: stdout"
            );
            let want = wd.sub(&s(&step["stderr"]));
            assert_eq!(
                script_lines(&out.stderr),
                want.lines().collect::<Vec<_>>(),
                "{name} step {i}: stderr {}",
                out.stderr
            );
            if let Some(kind) = step["raises"].as_str() {
                assert!(
                    out.stderr.contains(&format!("{RAISED}{kind}: ")),
                    "{name} step {i}: raise not named: {}",
                    out.stderr
                );
            }
        }
        assert_live_untouched(c, &wd, &name);
    }
}

/// Why: Fail-Open Check for every source read failure (#12291 W3c-5).
/// What: each `e-*` case and the ledger failure of `il-dir-env`: exit is the
/// library's (no panic), stdout is the script's (empty or degraded), one
/// stderr line per failing read, and an empty stdout leaves neither the
/// shadow dedupe state nor the owner-signal overlay behind.
/// Test: this test.
#[test]
fn every_live_source_failure_fails_open_with_one_stderr_line() {
    let g = golden();
    // (case, stderr lines): `e-settings-corrupt` fails two reads (the signal
    // sync and the effective state), each with its own line.
    let arms = [
        ("e-items-corrupt", 1),
        ("e-settings-corrupt", 2),
        ("e-aliases-corrupt", 1),
        ("e-intake-no-folder", 1),
        ("e-ledger-corrupt", 1),
        ("e-inbox-dir", 1),
        ("il-dir-env", 1),
    ];
    for (name, lines) in arms {
        let c = case(&g, name);
        let wd = world(c);
        let vars = vars(c, &wd, Some("live"));
        let step = &c["steps"][0];
        let out = run_step(&wd, &vars, &step["d"], step["now"].as_f64().expect("now"));
        assert_eq!(out.stdout, expected_stdout(&wd, step), "{name}: stdout");
        assert_eq!(out.stderr.lines().count(), lines, "{name}: {}", out.stderr);
        if out.stdout.is_empty() {
            let shadow = shadow_dir(&wd.w);
            assert!(
                !shadow.join("pending-hook-state.json").exists(),
                "{name}: state advanced"
            );
            assert!(
                !shadow.join("owner-signal.json").exists(),
                "{name}: signal advanced"
            );
        }
        assert_live_untouched(c, &wd, name);
    }
}

/// Why: #13300 and #12291 each edit the golden's stdout; neither may hide or
/// undo the other, in either order.
/// What: for every golden step both orders give one text; `e-intake-no-folder`
/// carries both edits, and the dropped line never takes a PM line with it.
/// Test: this test.
#[test]
fn the_two_golden_edits_commute() {
    let g = golden();
    for c in g["cases"].as_array().expect("cases") {
        for step in c["steps"].as_array().expect("steps") {
            let raw = s(&step["stdout"]);
            assert_eq!(
                tag_pm_lines(&without_no_folder_intake(&raw)),
                without_no_folder_intake(&tag_pm_lines(&raw)),
                "{}",
                c["name"]
            );
        }
    }
    let raw = s(&case(&g, "e-intake-no-folder")["steps"][0]["stdout"]);
    let both = tag_pm_lines(&without_no_folder_intake(&raw));
    let tags = |t: &str| t.matches("\\n[pm] ").count();
    assert!(tags(&both) > 0, "{both}");
    assert_eq!(tags(&both), tags(&tag_pm_lines(&raw)));
    assert!(!both.contains("INSTRUCTIONS INTAKE"), "{both}");
    let lines = |t: &str| t.matches("\\n").count();
    assert_eq!(lines(&both) + 1, lines(&raw), "more than one line dropped");
}

/// Why: #12291: the bundled `pending_hook_dedupe.py` has no intake step, so no
/// intake failure of any kind may reach the hook's stdout (critic HIGH).
/// What: `e-intake-no-folder` with each other intake failure set up (an
/// unreadable transcript, an unreadable store): stdout is the golden with no
/// intake line, stderr is one `instructions intake` line, and a seeded
/// `intake:s1` dedupe entry in the shadow is left as it was.
/// Test: this test.
#[test]
fn every_intake_failure_goes_to_stderr_only() {
    let g = golden();
    let c = case(&g, "e-intake-no-folder");
    let seeded = "{\"intake:s1\": {\"fp\": \"INSTRUCTIONS UNFILED: old\", \"last\": 1789999000.0}}";
    // (arm, setup): each leaves a failure other than the missing folder.
    type Setup<'a> = &'a dyn Fn(&World, &mut Vec<(String, String)>);
    let arms: [(&str, Setup); 2] = [
        ("unreadable transcript", &|wd, _| {
            let bad = wd.w.join("transcripts").join(&wd.proj).join("bad.jsonl");
            std::fs::create_dir_all(bad).expect("dir named .jsonl");
        }),
        ("unreadable store", &|wd, vars| {
            std::fs::create_dir_all(wd.w.join("transcripts").join(&wd.proj)).expect("folder");
            let root = wd.w.join("not-a-store");
            std::fs::write(&root, "a file\n").expect("file root");
            vars.push(("DASHBOARD_ROOT".into(), root.to_string_lossy().into_owned()));
        }),
    ];
    for (arm, setup) in arms {
        let wd = world(c);
        let mut vars = vars(c, &wd, Some("live"));
        setup(&wd, &mut vars);
        let state = shadow_dir(&wd.w).join("pending-hook-state.json");
        std::fs::create_dir_all(state.parent().expect("shadow")).expect("shadow");
        std::fs::write(&state, seeded).expect("seed");
        let step = &c["steps"][0];
        let out = run_step(&wd, &vars, &step["d"], step["now"].as_f64().expect("now"));
        assert!(
            !out.stdout.contains("INSTRUCTIONS INTAKE"),
            "{arm}: {}",
            out.stdout
        );
        assert_eq!(out.stdout, expected_stdout(&wd, step), "{arm}: stdout");
        let lines: Vec<&str> = out.stderr.lines().collect();
        assert_eq!(lines.len(), 1, "{arm}: {}", out.stderr);
        assert!(
            lines[0].starts_with("hooks: live: instructions intake: ")
                && !lines[0].contains("transcript folder not found"),
            "{arm}: {}",
            out.stderr
        );
        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(&state).expect("state")).expect("json");
        let before: Value = serde_json::from_str(seeded).expect("json");
        assert_eq!(
            after["intake:s1"], before["intake:s1"],
            "{arm}: state advanced"
        );
        assert_live_untouched(c, &wd, arm);
    }
}

/// Why: #12291: a corrupt `intake:<session>` dedupe entry failed the throttle
/// with no stderr line, so every intake failure was not one stderr line.
/// What: `smoke` (intake succeeds) with `"intake:s1": 5` seeded: stdout has no
/// intake line, stderr is exactly one `hooks: live:` line naming the error, and
/// the entry is left as it was.
/// Test: this test.
#[test]
fn a_corrupt_intake_throttle_entry_goes_to_stderr_only() {
    let g = golden();
    let c = case(&g, "smoke");
    let wd = world(c);
    let vars = vars(c, &wd, Some("live"));
    let state = shadow_dir(&wd.w).join("pending-hook-state.json");
    std::fs::create_dir_all(state.parent().expect("shadow")).expect("shadow");
    std::fs::write(&state, "{\"intake:s1\": 5}").expect("seed");
    let step = &c["steps"][0];
    let out = run_step(&wd, &vars, &step["d"], step["now"].as_f64().expect("now"));
    assert!(
        !out.stdout.contains("INSTRUCTIONS INTAKE"),
        "{}",
        out.stdout
    );
    let lines: Vec<&str> = out.stderr.lines().collect();
    assert_eq!(lines.len(), 1, "{}", out.stderr);
    assert!(lines[0].starts_with(LIVE_PREFIX), "{}", out.stderr);
    let after: Value =
        serde_json::from_str(&std::fs::read_to_string(&state).expect("state")).expect("json");
    assert_eq!(after["intake:s1"], 5, "state advanced");
}

/// Why: the owner-signal write is shadowed, so a later call must still see
/// it, as the script sees its own store write.
/// What: `signal-sequence`: the owner turn writes the overlay under the
/// shadow, not `meta/settings`; the third call (20 min on) reads the
/// auto-switched state through it.
/// Test: this test.
#[test]
fn the_owner_signal_lands_in_the_shadow_overlay() {
    let g = golden();
    let c = case(&g, "signal-sequence");
    let wd = world(c);
    let vars = vars(c, &wd, Some("live"));
    let steps = c["steps"].as_array().expect("steps");
    let first = run_step(
        &wd,
        &vars,
        &steps[0]["d"],
        steps[0]["now"].as_f64().expect("now"),
    );
    assert_eq!(first.stdout, expected_stdout(&wd, &steps[0]));
    let overlay = std::fs::read_to_string(shadow_dir(&wd.w).join("owner-signal.json"))
        .expect("overlay in the shadow");
    assert!(overlay.contains("turn in tm-architect"), "{overlay}");
    assert_live_untouched(c, &wd, "signal-sequence");
}

/// Why: a failed shadow write is a degraded line or a stderr line, never a
/// live write or a blocked call.
/// What: `local/shadow` is a plain file: the owner turn prints the script's
/// lines except the unread block, which reads `unread check failed`; stderr
/// names the signal write and the unmade state directory.
/// Test: this test.
#[test]
fn a_blocked_shadow_degrades_without_a_live_write() {
    let g = golden();
    let c = case(&g, "smoke");
    let wd = world(c);
    std::fs::create_dir_all(wd.w.join("local")).expect("local");
    std::fs::write(wd.w.join("local/shadow"), "not a directory\n").expect("block");
    let vars = vars(c, &wd, Some("live"));
    let step = &c["steps"][0];
    let out = run_step(&wd, &vars, &step["d"], step["now"].as_f64().expect("now"));
    assert!(
        out.stdout.contains("PM MESSAGES: unread check failed ("),
        "{}",
        out.stdout
    );
    assert!(
        out.stderr.contains("owner signal not recorded: "),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("cannot create"), "{}", out.stderr);
    assert_live_untouched(c, &wd, "blocked-shadow");
}

/// Why: the knob is the only switch; an unknown value must not turn the
/// live reads on.
/// What: `smoke` without the knob and with `ARCHITECT_HOOKS_SOURCES=bogus`
/// prints the no-op sources' output (the technical-level line only); the
/// bogus value adds one warning.
/// Test: this test.
#[test]
fn no_sources_stay_the_default() {
    let g = golden();
    let c = case(&g, "smoke");
    let step = &c["steps"][0];
    let now = step["now"].as_f64().expect("now");
    // #12291: the bundled label.
    let want = "{\"hookSpecificOutput\": {\"hookEventName\": \"UserPromptSubmit\", \"additionalContext\": \"TECH LEVEL: pm (outcome, cost, risk, reversibility, 4-6 sentences; issue and PR links ok, no file paths, SHAs, flags or job names)\"}}\n";
    for (knob, warn) in [(None, 0), (Some("none"), 0), (Some("bogus"), 1)] {
        let wd = world(c);
        let out = run_step(&wd, &vars(c, &wd, knob), &step["d"], now);
        assert_eq!(out.stdout, want, "{knob:?}");
        assert_eq!(out.stderr.lines().count(), warn, "{knob:?}: {}", out.stderr);
    }
}

fn bin(wd: &World, vars: &[(String, String)], stdin: &str) -> std::process::Output {
    let mut cmd = Command::new(BIN);
    cmd.arg("pending-hook-dedupe")
        .current_dir(&wd.w)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn");
    {
        use std::io::Write as _;
        let mut pipe = child.stdin.take().expect("stdin");
        pipe.write_all(stdin.as_bytes()).expect("stdin");
    }
    child.wait_with_output().expect("wait")
}

/// Why: binary smoke (#12291 W3c-5 AC5): the built entry, on the system
/// clock, prints the golden with the knob and the W3c-4 output without it.
/// What: the `smoke` world (no time-dependent line) through the binary, once
/// with `ARCHITECT_HOOKS_SOURCES=live` (stdout is the golden, exit 0, the
/// live files untouched) and once without (the level line only).
/// Test: this test.
#[test]
fn the_binary_prints_the_live_golden_only_with_the_knob() {
    let g = golden();
    let c = case(&g, "smoke");
    let step = &c["steps"][0];
    let wd = world(c);
    let live = bin(&wd, &vars(c, &wd, Some("live")), &step["d"].to_string());
    assert_eq!(
        String::from_utf8_lossy(&live.stdout),
        expected_stdout(&wd, step)
    );
    assert_eq!(live.status.code(), Some(0));
    assert_live_untouched(c, &wd, "smoke-bin");

    let wd = world(c);
    let off = bin(&wd, &vars(c, &wd, None), &step["d"].to_string());
    let text = String::from_utf8_lossy(&off.stdout);
    assert!(
        // #12291: the bundled label.
        text.contains("\"additionalContext\": \"TECH LEVEL: pm ("),
        "{text}"
    );
    assert!(!text.contains("OWNER ANSWERS"), "{text}");
    assert_eq!(off.status.code(), Some(0));
}
