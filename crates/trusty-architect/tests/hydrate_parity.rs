//! #12290 W3b-1: the hydrate goldens replay against the port.
//!
//! `fixtures/hydrate/gen.py` ran the frozen `hydrate.py` (P2 freeze
//! `0fbbc81eed`) on synthetic worlds: PM and Architect ILs, a tmux stand-in,
//! and shell stand-ins for datg, dashboard-db and architect-mcp. Each run here
//! rebuilds the world, runs `hydrate::cli::run` with the same argv, clock and
//! stand-ins (through `DATG_CMD`, `DASHBOARD_DB_CMD`, `ARCHITECT_MCP_CMD`), and
//! must match stdout, stderr and the exit code, with every file unchanged.
//! The error and empty-input cases (`empty`, `bad-since`, `dash-not-json`,
//! `dash-null`, `mcp-fails`, `architect-bad-shape`) replay with zero diffs too.

mod golden_source;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::bootstrap::hydrate::cli::{Deps, run};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hydrate/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn walk(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.insert(p.clone(), std::fs::read(&p).expect("read"));
            }
        }
    }
    out
}

/// A rebuilt world: the temp dir, the root `<W>` and its environment.
pub struct World {
    _dir: tempfile::TempDir,
    /// `<W>`.
    pub root: PathBuf,
    /// `<W>` as text.
    pub w: String,
    /// The environment the generator gave the script, with the port's command variables.
    pub env: Vec<(String, String)>,
}

/// Builds `case`'s world at the golden's fixed path length.
pub fn build(g: &Value, case: &Value) -> World {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let len = usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len");
    let pad = len
        .checked_sub(base.to_string_lossy().chars().count() + 1)
        .expect("the temp dir path is longer than the golden's w_len");
    let root = base.join("w".repeat(pad));
    std::fs::create_dir(&root).expect("mkdir");
    let w = root.to_string_lossy().into_owned();
    let wm = w.replace(['/', '.'], "-");
    for (rel, text) in case["files"].as_object().expect("files") {
        let p = root.join(rel.replace("<WM>", &wm));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    let tmux = root.join("bin/tmux");
    if tmux.exists() {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        // The first exec of a new file can wait on the macOS executable scan;
        // take that wait here, outside hydrate's 5 s tmux bound.
        let _ = std::process::Command::new(&tmux).arg("warm").output();
    }
    let env = vec![
        ("PATH".to_owned(), format!("{w}/bin:/usr/bin:/bin")),
        ("HOME".to_owned(), format!("{w}/home")),
        ("INSTRUCTIONS_TRANSCRIPTS".to_owned(), format!("{w}/tx")),
        ("DATG_CMD".to_owned(), format!("/bin/sh {w}/datg.sh")),
        (
            "DASHBOARD_DB_CMD".to_owned(),
            format!("/bin/sh {w}/dash.sh"),
        ),
        (
            "ARCHITECT_MCP_CMD".to_owned(),
            format!("/bin/sh {w}/mcp.sh"),
        ),
    ];
    World {
        _dir: dir,
        root,
        w,
        env,
    }
}

fn args_of(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("args")
        .iter()
        .map(|a| a.as_str().expect("arg").to_owned())
        .collect()
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the freeze and `hydrate.py` with what it imports.
/// Test: this test.
#[test]
fn hydrate_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in [
        "hydrate.py",
        "datg.py",
        "instructions_intake.py",
        "instructions_verify.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}

/// Why: the port is a drop-in only if every recorded run answers as the script did.
/// What: replays each case's runs on a rebuilt world; see the module doc.
/// Test: this test.
#[test]
fn hydrate_goldens_replay_against_the_port() {
    let g = golden();
    let clock = FakeClock::new(g["now"].as_f64().expect("now"));
    let mut problems = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let wd = build(&g, case);
        let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let deps = Deps {
            clock: &clock,
            env: &lookup,
            environ: &wd.env,
            checkout: Some(&wd.root),
            datg: Vec::new(),
            dashboard: Vec::new(),
        };
        for (i, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let before = walk(&wd.root);
            let out = run(&args_of(&want["args"]), &deps);
            let tag = format!("{name} run {i} {}", want["args"]);
            let scrub = |s: &str| {
                s.replace(&wd.w.replace(['/', '.'], "-"), "<WM>")
                    .replace(&wd.w, "<W>")
            };
            let got = [
                ("stdout", Value::String(scrub(&out.stdout))),
                ("stderr", Value::String(scrub(&out.stderr))),
                ("code", Value::from(out.code)),
            ];
            for (what, v) in got {
                if v != want[what] {
                    problems.push(format!("{tag}: {what}:\n got {v}\nwant {}", want[what]));
                }
            }
            if walk(&wd.root) != before {
                problems.push(format!("{tag}: a file changed"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: a bad command line must read as the script's.
/// What: `-h`, an unknown option, a missing value, a bad int and an extra argument.
/// Test: this test.
#[test]
fn hydrate_cli_goldens_replay_against_the_port() {
    let clock = FakeClock::new(0.0);
    let deps = Deps {
        clock: &clock,
        env: &|_| None,
        environ: &[],
        checkout: None,
        datg: Vec::new(),
        dashboard: Vec::new(),
    };
    for want in golden()["cli"].as_array().expect("cli") {
        let args = args_of(&want["args"]);
        let out = run(&args, &deps);
        assert_eq!(
            out.stdout,
            want["stdout"].as_str().expect("out"),
            "{args:?}"
        );
        assert_eq!(
            out.stderr,
            want["stderr"].as_str().expect("err"),
            "{args:?}"
        );
        assert_eq!(
            i64::from(out.code),
            want["code"].as_i64().expect("code"),
            "{args:?}"
        );
    }
}

/// Why: the shipped binary must route the verb to the port.
/// What: `trusty-architect-il-jobs hydrate --since ...` run in the `empty`
/// world (with an `ARCHITECT.md` so the checkout is found) prints the
/// recorded report.
/// Test: this test.
#[test]
fn the_binary_runs_hydrate() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "empty")
        .expect("case");
    let wd = build(&g, case);
    std::fs::write(wd.root.join("ARCHITECT.md"), "# test\n").expect("marker");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-il-jobs"))
        .env_clear()
        .envs(wd.env.iter().cloned())
        .current_dir(&wd.root)
        .args(["hydrate", "--since", "2026-10-17T05:00Z"])
        .output()
        .expect("run");
    let text = String::from_utf8_lossy(&out.stdout).replace(&wd.w, "<W>");
    assert!(
        text.starts_with("# HYDRATE since 2026-10-17T05:00Z (--since 2026-10-17T05:00Z), now "),
        "{text}"
    );
    assert!(
        text.contains("## PM sessions (0 live, 0 changed)\n## Open D/B (0)\n## Unread MCP: 0\n"),
        "{text}"
    );
    assert_eq!(out.status.code(), Some(0));
}
