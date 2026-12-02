//! #12295 W3f-1: the db-ro goldens replay against the port.
//!
//! `fixtures/secrets_client/gen_dbro.py` ran the frozen `db-ro.py` (P2 freeze
//! `0fbbc81eed`) through `runner.py`, which stubs the script's Keychain
//! source (HOLD D78), on synthetic worlds: shell stand-ins for psql, neonctl
//! and vercel answer from files and log each call. Each run here rebuilds the
//! world, runs `secrets_client::dbro::run` with the same argv and
//! environment (the `secrets` source through `ARCHITECT_SECRET_CMD`), and
//! must match stdout, stderr, the exit code and every file under the world
//! afterwards, except the [`DEPARTURES`] (see the README).

mod golden_source;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::secrets_client::{Options, SystemProc, dbro};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/secrets_client/dbro.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// `(case, run, stderr, code)` the port answers on purpose. #12295: the
/// `secrets` source runs the operator command, not the Keychain, so a missing
/// value reads as that command's failure.
const DEPARTURES: [(&str, usize, &str, i32); 1] = [(
    "neon-fails",
    1,
    "db-ro: the secret command failed for key DB_URL (exit 1)\n",
    2,
)];

fn walk(root: &Path, w: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let p = e.path();
            let rel = p
                .strip_prefix(root)
                .expect("rel")
                .to_string_lossy()
                .into_owned();
            if p.is_dir() {
                stack.push(p);
            } else if !rel.starts_with("bin/") {
                out.insert(
                    rel,
                    std::fs::read_to_string(&p).expect("text").replace(w, "<W>"),
                );
            }
        }
    }
    out
}

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    w: String,
    env: Vec<(String, String)>,
}

fn build(g: &Value, files: &serde_json::Map<String, Value>) -> World {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let len = usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len");
    let pad = len
        .checked_sub(base.to_string_lossy().chars().count() + 1)
        .expect("the temp dir path is longer than the golden's w_len");
    let root = base.join("w".repeat(pad));
    std::fs::create_dir(&root).expect("mkdir");
    let w = root.to_string_lossy().into_owned();
    for (rel, text) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
        if rel.starts_with("bin/") {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }
    let env = g["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
        .collect();
    World {
        _dir: dir,
        root,
        w,
        env,
    }
}

fn args_of(v: &Value, w: &str) -> Vec<String> {
    v.as_array()
        .expect("args")
        .iter()
        .map(|a| a.as_str().expect("arg").replace("<W>", w))
        .collect()
}

fn run(wd: &World, args: &[String]) -> trusty_architect::spec_drift::Outcome {
    let opts = Options {
        environ: wd.env.clone(),
        cwd: wd.root.clone(),
        checkout: None,
        proc: &SystemProc,
    };
    dbro::run(args, &opts)
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the freeze and `db-ro.py`.
/// Test: this test.
#[test]
fn dbro_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert!(g["source"]["scripts"].get("db-ro.py").is_some());
}

/// Why: the port is a drop-in only if every recorded run answers as the script did.
/// What: replays each case's runs on a rebuilt world; see the module doc.
/// The secret never appears in any port output.
/// Test: this test.
#[test]
fn dbro_goldens_replay_against_the_port() {
    let g = golden();
    let secret = g["secret"].as_str().expect("secret");
    let mut problems = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let wd = build(&g, case["files"].as_object().expect("files"));
        for (i, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let out = run(&wd, &args_of(&want["args"], &wd.w));
            let tag = format!("{name} run {i}");
            let scrub = |s: &str| s.replace(&wd.w, "<W>");
            let (stdout, stderr) = (scrub(&out.stdout), scrub(&out.stderr));
            if stdout.contains(secret) || stderr.contains(secret) {
                problems.push(format!("{tag}: the secret reached the output"));
            }
            if let Some(d) = DEPARTURES.iter().find(|d| d.0 == name && d.1 == i) {
                if stderr != d.2 || out.code != d.3 {
                    problems.push(format!(
                        "{tag}: departure: code {} stderr {stderr:?}",
                        out.code
                    ));
                }
                continue;
            }
            let mut check = |what: &str, got: Value, exp: &Value| {
                if &got != exp {
                    problems.push(format!("{tag}: {what}:\n got {got}\nwant {exp}"));
                }
            };
            check("code", Value::from(out.code), &want["code"]);
            check("stdout", Value::String(stdout), &want["stdout"]);
            check("stderr", Value::String(stderr), &want["stderr"]);
            let after = walk(&wd.root, &wd.w);
            let exp = want["files"].as_object().expect("files");
            let keys: BTreeSet<&String> = after.keys().chain(exp.keys()).collect();
            for k in keys {
                let got = after
                    .get(k)
                    .map_or(Value::Null, |t| Value::String(t.clone()));
                check(
                    &format!("file {k}"),
                    got,
                    exp.get(k).unwrap_or(&Value::Null),
                );
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: a bad command line must read as the script's.
/// What: `-h`, missing arguments, bad choices and bad int values.
/// Test: this test.
#[test]
fn dbro_cli_goldens_replay() {
    let g = golden();
    let wd = build(&g, &serde_json::Map::new());
    for want in g["cli"].as_array().expect("cli") {
        let args = args_of(&want["args"], &wd.w);
        let out = run(&wd, &args);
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
/// What: `trusty-architect-cli-profile db-ro whereis` on the `whereis` world
/// prints the recorded header and JSON.
/// Test: this test.
#[test]
fn the_binary_runs_db_ro() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "whereis")
        .expect("case");
    let wd = build(&g, case["files"].as_object().expect("files"));
    let want = &case["runs"][0];
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-cli-profile"))
        .env_clear()
        .envs(wd.env.iter().cloned())
        .current_dir(&wd.root)
        .arg("db-ro")
        .args(args_of(&want["args"], &wd.w))
        .output()
        .expect("run");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        want["stdout"].as_str().expect("out")
    );
    assert_eq!(out.status.code(), Some(0));
}
