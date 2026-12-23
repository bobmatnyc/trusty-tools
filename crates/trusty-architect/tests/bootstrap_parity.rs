//! #12290 W3b-1: the init.sh, doctor.sh and architect-start.sh goldens replay against the port.
//!
//! `fixtures/bootstrap/gen.py` ran init.sh and doctor.sh at the P2 freeze
//! `0fbbc81eed` and (#12433) architect-start.sh and
//! architect_config.py from the bundled `python/trusty-architect/scripts` at
//! trusty-tools `6ef3c3d5ad`, in synthetic checkouts with shell stand-ins for the hook installer, the
//! poller start, the RC restore and datg, and a tmux stand-in. Each run here
//! rebuilds the checkout, runs the port's verb with the same argv and
//! environment (`DATG_CMD` naming the datg stand-in), and must match stdout,
//! stderr, the exit code and every file, symlink and directory afterwards,
//! except where the port departs on purpose: [`departure`] (see the README)
//! with the check that holds instead.

mod golden_source;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use golden_source::{bundled_source_problems, source_problems};
use serde_json::{Value, json};
use trusty_architect::bootstrap::{Deps, doctor, init, start};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bootstrap/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// Files, symlinks and directories under `root`, as the generator's `snapshot` records them.
fn snapshot(root: &Path, w: &str) -> Value {
    let (mut files, mut links, mut dirs) = (BTreeMap::new(), BTreeMap::new(), Vec::new());
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let p = e.path();
            let rel = p
                .strip_prefix(root)
                .expect("rel")
                .to_string_lossy()
                .into_owned();
            let meta = std::fs::symlink_metadata(&p).expect("meta");
            if meta.file_type().is_symlink() {
                let t = std::fs::read_link(&p).expect("link");
                links.insert(rel, Value::String(t.to_string_lossy().replace(w, "<W>")));
            } else if meta.is_dir() {
                dirs.push(Value::String(rel));
                stack.push(p);
            } else {
                let text = std::fs::read_to_string(&p).expect("text").replace(w, "<W>");
                files.insert(rel, Value::String(text));
            }
        }
    }
    dirs.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    json!({"files": files, "links": links, "dirs": dirs})
}

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    w: String,
    env: Vec<(String, String)>,
}

fn build(g: &Value, case: &Value) -> World {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let len = usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len");
    let pad = len
        .checked_sub(base.to_string_lossy().chars().count() + 1)
        .expect("the temp dir path is longer than the golden's w_len");
    let root = base.join("w".repeat(pad));
    std::fs::create_dir(&root).expect("mkdir");
    let w = root.to_string_lossy().into_owned();
    let start = &case["start"];
    for d in start["dirs"].as_array().expect("dirs") {
        std::fs::create_dir_all(root.join(d.as_str().expect("dir"))).expect("mkdir");
    }
    for (rel, text) in start["files"].as_object().expect("files") {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    for (rel, target) in start["links"].as_object().expect("links") {
        let t = target.as_str().expect("target").replace("<W>", &w);
        std::os::unix::fs::symlink(t, root.join(rel)).expect("symlink");
    }
    for rel in case["exec"].as_array().expect("exec") {
        let p = root.join(rel.as_str().expect("exec"));
        if p.exists() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }
    let mut env: Vec<(String, String)> = g["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
        .collect();
    env.push(("DATG_CMD".into(), format!("/bin/sh {w}/datg.sh")));
    // #12433: a case's own variables (ARCHITECT_SESSION, TMUX_SOCKET).
    if let Some(extra) = case["env"].as_object() {
        for (k, v) in extra {
            env.retain(|(n, _)| n != k);
            env.push((k.clone(), v.as_str().expect("v").replace("<W>", &w)));
        }
    }
    World {
        _dir: dir,
        root,
        w,
        env,
    }
}

/// The bundled script's last line when the poller does not start (#12433).
const STOPPED: &str = "\nnot started: start-fleet-poll.sh failed (see above)\n";

/// The check that holds instead of equality for a case the port answers differently on purpose.
/// `None`: the case is not a departure.
fn departure(name: &str, want: &Value, got: (&str, &str, i32), tree_ok: bool) -> Option<bool> {
    let (stdout, stderr, code) = got;
    let code = i64::from(code);
    let w_out = want["stdout"].as_str().unwrap_or("");
    let w_err = want["stderr"].as_str().unwrap_or("");
    let w_code = want["code"].as_i64().unwrap_or(-1);
    let ok = match name {
        // #12290: a settings file that does not parse is one `init:` line, not a traceback.
        "init-settings-null-env" | "init-settings-corrupt" => {
            let reason = w_err.trim_end().split_once(": ").map_or("", |(_, r)| r);
            code == 1
                && stdout == w_out
                && stderr.contains(reason)
                && stderr.starts_with("init: .claude/settings.json: ")
        }
        // #12290: a failed RC restore exits 1 (the bundled script exits 0).
        "start-rc-fails" => code == 1 && stdout == w_out && stderr == w_err,
        // #12290: the port names the poller script in its own line where bash prints its error.
        "start-poll-missing" => {
            code == w_code
                && stdout == w_out
                && stderr.starts_with("architect-start: <W>/scripts/start-fleet-poll.sh: ")
                && stderr.contains("No such file or directory")
                && stderr.ends_with(STOPPED)
                && w_err.ends_with(STOPPED)
        }
        _ => return None,
    };
    Some(ok && tree_ok)
}

fn run_verb(script: &str, args: &[String], d: &Deps<'_>) -> trusty_architect::spec_drift::Outcome {
    match script {
        "init.sh" => init::run(args, d),
        "doctor.sh" => doctor::run(args, d),
        "architect-start.sh" => start::run(args, d),
        other => panic!("no verb for {other}"),
    }
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the freeze and init.sh and doctor.sh; `bundled_source`
/// (#12433) names the trusty-tools commit, architect-start.sh and architect_config.py.
/// Test: this test.
#[test]
fn bootstrap_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert_eq!(bundled_source_problems(&g), Vec::<String>::new());
    for s in ["init.sh", "doctor.sh"] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
    for s in ["architect-start.sh", "architect_config.py"] {
        assert!(
            g["bundled_source"]["scripts"].get(s).is_some(),
            "{s} has no bundled source"
        );
    }
}

/// Why: the port is a drop-in only if every recorded run answers as the script did.
/// What: replays each case's runs on a rebuilt checkout; see the module doc.
/// Test: this test.
#[test]
fn bootstrap_goldens_replay_against_the_port() {
    let g = golden();
    let mut problems = Vec::new();
    let mut departures = 0;
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let wd = build(&g, case);
        let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let deps = Deps {
            env: &lookup,
            environ: &wd.env,
            checkout: Some(&wd.root),
            datg: Vec::new(),
        };
        for (i, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let args: Vec<String> = want["args"]
                .as_array()
                .expect("args")
                .iter()
                .map(|a| a.as_str().expect("arg").to_owned())
                .collect();
            let script = want["script"].as_str().expect("script");
            let out = run_verb(script, &args, &deps);
            let tag = format!("{name} run {i} {script} {args:?}");
            let (stdout, stderr) = (
                out.stdout.replace(&wd.w, "<W>"),
                out.stderr.replace(&wd.w, "<W>"),
            );
            let tree = snapshot(&wd.root, &wd.w);
            if let Some(ok) = departure(
                name,
                want,
                (&stdout, &stderr, out.code),
                tree == want["tree"],
            ) {
                departures += 1;
                if !ok {
                    problems.push(format!(
                        "{tag}: departure: code {} stdout {stdout:?} stderr {stderr:?}",
                        out.code
                    ));
                }
                continue;
            }
            let got = [
                ("stdout", Value::String(stdout)),
                ("stderr", Value::String(stderr)),
                ("code", Value::from(out.code)),
                ("tree", tree),
            ];
            for (what, v) in got {
                if v != want[what] {
                    problems.push(format!("{tag}: {what}:\n got {v}\nwant {}", want[what]));
                }
            }
        }
    }
    // #12433: start-poll-fails and init-start-poll-fails now match the bundled script.
    assert_eq!(departures, 4, "every departure case ran");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: the shipped binary must route the verbs to the port.
/// What: `trusty-architect-session doctor --no-host` in the `doctor-complete`
/// checkout prints the recorded report and exits 0.
/// Test: this test.
#[test]
fn the_binary_runs_doctor() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "doctor-complete")
        .expect("case");
    let wd = build(&g, case);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-session"))
        .env_clear()
        .envs(wd.env.iter().cloned())
        .current_dir(&wd.root)
        .args(["doctor", "--no-host"])
        .output()
        .expect("run");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        case["runs"][0]["stdout"].as_str().expect("stdout")
    );
    assert_eq!(out.status.code(), Some(0));
}
