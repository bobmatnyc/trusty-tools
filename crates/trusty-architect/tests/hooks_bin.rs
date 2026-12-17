//! #12291 W3c-3: the `trusty-architect-hooks` binary and its `hooks::cli`
//! entry.
//!
//! One golden case per hook is replayed through the built binary in a
//! synthetic checkout (an `ARCHITECT.md` in a temp dir, a clean
//! environment), so stdout must match what the library port and the Python
//! goldens agree on. The error arms check that the binary never blocks and
//! never reports a pass it did not make. The owner is the synthetic `Ann`,
//! set through `ARCHITECT_OWNER_NAME`; ids are `aq-` ids.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::hooks::cli::{self, Deps, Printed, USAGE, shadow_dir};
use trusty_architect::hooks::dash_footer_stop::OWNER_UNSET;
use trusty_architect::hooks::footer_cycle::STATE_REL;
use trusty_architect::hooks::live_writes::SystemEffects;

const OWNER: &str = "Ann";
const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-hooks");

fn golden(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hooks")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn case<'a>(g: &'a Value, section: &[&str], name: &str) -> &'a Value {
    let mut v = g;
    for k in section {
        v = &v[*k];
    }
    v.as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no case {name}"))
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// A synthetic checkout: a temp dir holding `ARCHITECT.md`, canonical so the
/// binary's `current_dir` and the golden substitution agree (macOS `/var`).
fn checkout() -> (tempfile::TempDir, PathBuf, String) {
    let dir = tempfile::tempdir().expect("tmp");
    let w = dir.path().canonicalize().expect("canonical");
    std::fs::write(w.join("ARCHITECT.md"), "synthetic\n").expect("marker");
    let ws = w.to_string_lossy().into_owned();
    (dir, w, ws)
}

fn write(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(p, text).expect("write");
}

/// Runs the binary in `w` with only `vars` (plus PATH and HOME) set.
fn bin(hook: &[&str], stdin: &[u8], w: &Path, vars: &[(&str, String)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(hook)
        .current_dir(w)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", w)
        .env("ARCHITECT_OWNER_NAME", OWNER)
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
        pipe.write_all(stdin).expect("write stdin");
    }
    child.wait_with_output().expect("wait")
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// The `prose-poll` world of the W3c-2 golden: ledger, `ILIO_DIR`, transcript.
fn stop_world(g: &Value, w: &Path, ws: &str) -> (Vec<(&'static str, String)>, String) {
    let c = case(g, &["stop"], "prose-poll");
    write(
        &w.join("il/.trusty-mpm/datg/state.json"),
        &g["state"].to_string(),
    );
    std::fs::create_dir_all(w.join("ilio")).expect("ilio");
    let lines: Vec<String> = c["transcript"]
        .as_array()
        .expect("lines")
        .iter()
        .map(s)
        .collect();
    write(&w.join("t.jsonl"), &(lines.join("\n") + "\n"));
    let vars = vec![
        ("ILIO_PROJECT", format!("{ws}/il")),
        ("ILIO_DIR", format!("{ws}/ilio")),
    ];
    (vars, s(&c["stdin"]).replace("<W>", ws))
}

/// Why: binary smoke for every hook: the built entry prints what the
/// library port prints for the same golden case, and exits 0.
/// What: `footer-absent`, `start-session` (W3c-1 golden), `prose-poll`
/// (W3c-2 `stop`) and `empty` (W3c-2 `build`, with the no-op sources).
/// Test: this test.
#[test]
fn the_binary_replays_one_golden_per_hook() {
    let g1 = golden("golden.json");
    let g2 = golden("golden_w3c2.json");

    let (_d, w, ws) = checkout();
    let c = case(&g1, &["footer"], "footer-absent");
    for (rel, t) in c["files"].as_object().expect("files") {
        write(&w.join(rel), t.as_str().expect("text"));
    }
    let chat = format!("[{OWNER} chat");
    write(
        &w.join("t.jsonl"),
        &s(&c["transcript"]).replace("<CHAT>", &chat),
    );
    let vars = [("DASHBOARD_ROOT", format!("{ws}/store"))];
    let out = bin(
        &["dash-footer-stop"],
        s(&c["stdin"]).replace("<W>", &ws).as_bytes(),
        &w,
        &vars,
    );
    assert_eq!(text(&out.stdout).replace(&ws, "<W>"), s(&c["stdout"]));
    assert_eq!(out.status.code(), Some(0));

    let (_d, w, ws) = checkout();
    let c = case(&g1, &["start"], "start-session");
    let out = bin(&["ilio-start"], s(&c["stdin"]).as_bytes(), &w, &[]);
    assert_eq!(text(&out.stdout).replace(&ws, "<REPO>"), s(&c["stdout"]));
    assert_eq!(out.status.code(), Some(0));

    let (_d, w, ws) = checkout();
    let (vars, stdin) = stop_world(&g2, &w, &ws);
    let out = bin(&["ilio-stop"], stdin.as_bytes(), &w, &vars);
    let want = s(&case(&g2, &["stop"], "prose-poll")["stdout"]);
    assert_eq!(text(&out.stdout), want);
    assert_eq!(out.status.code(), Some(0));
    assert!(shadow_dir(&w).join("ilio/stop-rejects.json").is_file());
    assert!(
        !w.join("ilio/stop-rejects.json").exists(),
        "live ilio dir written"
    );

    let (_d, w, _ws) = checkout();
    let c = case(&g2, &["dedupe", "build"], "empty");
    let out = bin(
        &["pending-hook-dedupe"],
        c["d"].to_string().as_bytes(),
        &w,
        &[],
    );
    let want = s(&c["stdout"]).replace("<OWNER>", OWNER) + "\n";
    assert_eq!(text(&out.stdout), want);
    assert_eq!(out.status.code(), Some(0));
}

/// Why: AC2 of #12034: malformed input never blocks.
/// What: stdin that is neither UTF-8 nor JSON prints nothing and exits 0 for
/// the three hooks that refuse it, naming the error on stderr;
/// pending-hook-dedupe reads it as `{}`, as the script's `except ValueError`.
/// Test: this test.
#[test]
fn malformed_stdin_prints_nothing_and_exits_zero() {
    let bad = b"\xff{not json";
    for hook in ["dash-footer-stop", "ilio-start", "ilio-stop"] {
        let (_d, w, _ws) = checkout();
        let out = bin(&[hook], bad, &w, &[]);
        assert_eq!(text(&out.stdout), "", "{hook}: printed on malformed stdin");
        assert_eq!(out.status.code(), Some(0), "{hook}: blocked");
        let err = text(&out.stderr);
        assert!(
            err.contains(&format!("trusty-architect-hooks: {hook}: hook input")),
            "{hook}: {err}"
        );
    }
    let (_d, w, _ws) = checkout();
    let malformed = bin(&["pending-hook-dedupe"], bad, &w, &[]);
    let (_d, w, _ws) = checkout();
    let empty = bin(&["pending-hook-dedupe"], b"{}", &w, &[]);
    assert_eq!(malformed.status.code(), Some(0));
    assert_eq!(text(&malformed.stdout), text(&empty.stdout));
}

fn deps_run(
    argv: &[&str],
    stdin: &[u8],
    w: &Path,
    checkout: Option<&Path>,
    vars: &[(&str, String)],
) -> Printed {
    let env = |k: &str| {
        if k == "ARCHITECT_OWNER_NAME" {
            return Some(OWNER.to_owned());
        }
        vars.iter().find(|(x, _)| *x == k).map(|(_, v)| v.clone())
    };
    let deps = Deps {
        env: &env,
        cwd: w,
        checkout,
        clock: Arc::new(FakeClock::new(1_790_000_000.5)),
        pane_session: &|_| None,
        effects: &SystemEffects,
    };
    let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
    cli::run(&argv, stdin, &deps)
}

/// Why: a hook command with a typo or run outside the checkout must not
/// block a turn, and must say why.
/// What: no hook, two hooks, an unknown hook, and no checkout each print
/// nothing on stdout and the reason on stderr; the binary exits 0.
/// Test: this test.
#[test]
fn bad_arguments_and_no_checkout_fail_open() {
    let (_d, w, _ws) = checkout();
    for argv in [&[][..], &["ilio-stop", "ilio-start"], &["ilio-stopp"]] {
        let out = deps_run(argv, b"{}", &w, Some(&w), &[]);
        assert_eq!(out.stdout, "", "{argv:?}");
        assert_eq!(out.stderr, format!("trusty-architect-hooks: {USAGE}\n"));
    }
    let out = deps_run(&["ilio-start"], b"{}", &w, None, &[]);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr.contains("no Architect checkout"),
        "{}",
        out.stderr
    );
    let none = bin(&[], b"{}", &w, &[]);
    assert_eq!(
        (text(&none.stdout).as_str(), none.status.code()),
        ("", Some(0))
    );
}

/// Why: a failure must never block the turn or advance the reject counter
/// while reading as a pass.
/// What: ilio-stop with `local/shadow` a plain file: the metrics write
/// fails, stdout is empty, stderr names the write error, and no reject
/// counter exists anywhere. pending-hook-dedupe in the same world still
/// prints (the script's save swallows OSError) and warns that its state
/// directory could not be made.
/// Test: this test.
#[test]
fn a_blocked_shadow_reports_the_error_and_advances_nothing() {
    let g2 = golden("golden_w3c2.json");
    let (_d, w, ws) = checkout();
    let (vars, stdin) = stop_world(&g2, &w, &ws);
    write(&w.join("local/shadow"), "not a directory\n");
    let out = deps_run(&["ilio-stop"], stdin.as_bytes(), &w, Some(&w), &vars);
    assert_eq!(out.stdout, "", "a failed write still blocked the turn");
    assert!(out.stderr.contains("cannot write"), "{}", out.stderr);
    assert!(!w.join("ilio/stop-rejects.json").exists());
    assert_eq!(
        std::fs::read_to_string(w.join("local/shadow")).expect("read"),
        "not a directory\n"
    );

    let out = deps_run(&["pending-hook-dedupe"], b"{}", &w, Some(&w), &[]);
    assert!(
        out.stdout.starts_with("{\"hookSpecificOutput\""),
        "{}",
        out.stdout
    );
    assert!(out.stderr.contains("cannot create"), "{}", out.stderr);
}

/// Why: the dedupe throttles only work if their state persists, and it must
/// persist in the shadow, never the live inbox.
/// What: the `empty` golden case twice on one clock: the first run matches
/// the golden, the state file lands under [`shadow_dir`], and the second run
/// is throttled to nothing.
/// Test: this test.
#[test]
fn pending_hook_dedupe_matches_the_empty_golden() {
    let g2 = golden("golden_w3c2.json");
    let c = case(&g2, &["dedupe", "build"], "empty");
    let (_d, w, _ws) = checkout();
    let first = deps_run(
        &["pending-hook-dedupe"],
        c["d"].to_string().as_bytes(),
        &w,
        Some(&w),
        &[],
    );
    assert_eq!(
        first.stdout,
        s(&c["stdout"]).replace("<OWNER>", OWNER) + "\n"
    );
    assert_eq!(first.stderr, "");
    assert!(shadow_dir(&w).join("pending-hook-state.json").is_file());
    assert!(!w.join("inbox").exists(), "live inbox written");
    let second = deps_run(
        &["pending-hook-dedupe"],
        c["d"].to_string().as_bytes(),
        &w,
        Some(&w),
        &[],
    );
    assert_eq!(second.stdout, "");
}

/// Why: the owner name is config, and a broken config must fail permissive.
/// What: `ARCHITECT_CONFIG` naming a file that is not JSON (and no
/// `ARCHITECT_OWNER_NAME`): the Stop hook prints nothing, warns with the
/// config error and the owner-unset line, and exits 0.
/// Test: this test.
#[test]
fn a_config_error_exempts_the_footer_with_a_warning() {
    let (_d, w, ws) = checkout();
    write(&w.join("bad.json"), "{not json");
    write(
        &w.join("t.jsonl"),
        "{\"type\": \"user\", \"message\": {\"role\": \"user\", \"content\": \"hi\"}}\n",
    );
    let env = |k: &str| (k == "ARCHITECT_CONFIG").then(|| format!("{ws}/bad.json"));
    let deps = Deps {
        env: &env,
        cwd: &w,
        checkout: Some(&w),
        clock: Arc::new(FakeClock::new(1_790_000_000.5)),
        pane_session: &|_| None,
        effects: &SystemEffects,
    };
    let stdin = format!("{{\"transcript_path\": \"{ws}/t.jsonl\"}}");
    let out = cli::run(&["dash-footer-stop".to_owned()], stdin.as_bytes(), &deps);
    assert_eq!(out.stdout, "");
    assert!(out.stderr.starts_with("hooks: config: "), "{}", out.stderr);
    assert!(out.stderr.contains(OWNER_UNSET), "{}", out.stderr);
}

/// Why: a named verb writes only to the shadow, and the footer-cycle
/// counter is one of its files (#12291); the router's live path is pinned
/// by `every_hook_entry_keeps_its_output_through_its_rule`.
/// What: `dash-footer-stop` on a non-owner turn ending in an il block
/// prints nothing and writes `{"n": 1}` to `meta/footer-cycle.json` under
/// [`shadow_dir`]; the live [`STATE_REL`] counter is never created.
/// Test: this test.
#[test]
fn the_named_footer_verb_counts_in_the_shadow() {
    let (_d, w, ws) = checkout();
    let user = serde_json::json!({"type": "user",
        "message": {"role": "user", "content": "[poll 11:20Z] queue quiet"}});
    let reply = serde_json::json!({"type": "assistant", "message": {"role": "assistant",
        "content": [{"type": "text", "text": "Queue checked.\n```il\ntask: fx-T01\ndone: read the queue\n```\n"}]}});
    write(&w.join("t.jsonl"), &format!("{user}\n{reply}\n"));
    let stdin = format!("{{\"transcript_path\": \"{ws}/t.jsonl\"}}");
    let out = deps_run(&["dash-footer-stop"], stdin.as_bytes(), &w, Some(&w), &[]);
    assert_eq!(out.stdout, "");
    assert_eq!(out.stderr, "");
    let shadow = shadow_dir(&w).join("meta").join("footer-cycle.json");
    assert_eq!(
        std::fs::read_to_string(&shadow).ok().as_deref(),
        Some("{\"n\": 1}\n")
    );
    assert!(!w.join(STATE_REL).exists(), "live counter written");
}

/// Why: `std::env::args` panics on a non-UTF-8 argument before any guard,
/// and the binary must fail permissive on every path (#12291).
/// What: the built binary with one argument that is not UTF-8 exits 0,
/// prints nothing on stdout, and one usage line on stderr.
/// Test: this test.
#[test]
fn a_non_utf8_argument_prints_nothing_and_exits_zero() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let (_d, w, _ws) = checkout();
    let out = Command::new(BIN)
        .arg(OsStr::from_bytes(b"ilio-stop\xff"))
        .current_dir(&w)
        .env_clear()
        .env("HOME", &w)
        .stdin(Stdio::null())
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        format!("trusty-architect-hooks: {USAGE}\n")
    );
}

/// Why: a panic anywhere in hook handling must not exit 101 or print a
/// backtrace (#12291). No input panics the port, so the wrapper the binary
/// runs every hook through is driven with a closure that panics.
/// What: `fail_open` over a panic prints nothing on stdout and exactly one
/// stderr line carrying the message; over a normal run it returns the
/// run's output unchanged.
/// Test: this test.
#[test]
fn a_panic_prints_nothing_and_one_stderr_line() {
    let out = cli::fail_open(|| panic!("aq-7 boom\nsecond line"));
    assert_eq!(out.stdout, "");
    assert_eq!(
        out.stderr,
        "trusty-architect-hooks: panic: aq-7 boom second line\n"
    );
    let ok = Printed {
        stdout: "x\n".to_owned(),
        stderr: String::new(),
    };
    assert_eq!(cli::fail_open(|| ok.clone()), ok);
}
