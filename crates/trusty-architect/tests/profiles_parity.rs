//! #12285: `cli-profile.py` / `cli_profiles.py` goldens replay against the port.
//!
//! `fixtures/profiles/gen.py` ran the scripts on a temp copy of this
//! fixture tree with git and every auth check faked from `fakes.json`; here
//! the same tree, the same fakes and the same argv run through
//! `profiles::cli::run`. `ROOT` in a golden is the temp root. The golden's
//! `source` names the Architect freeze commit the scripts came from (#12285).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use trusty_architect::profiles::cli::{Options, run};
use trusty_architect::profiles::{RunReply, Runner, SnapshotArgs, SnapshotCache};

mod golden_source;
use golden_source::source_problems;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// git and the auth checks, answered from `fakes.json`.
struct Fakes {
    table: Value,
    checks: AtomicUsize,
}

impl Runner for Fakes {
    fn run(&self, argv: &[String], env: Option<&[(String, String)]>, _t: Duration) -> RunReply {
        let reply = |row: &Value| match row {
            Value::String(s) if s == "notfound" => RunReply::NotFound,
            Value::String(s) if s == "timeout" => RunReply::TimedOut,
            Value::Array(r) => RunReply::Done {
                code: r[0].as_i64().unwrap() as i32,
                stdout: r[1].as_str().unwrap().to_owned(),
                stderr: r[2].as_str().unwrap().to_owned(),
            },
            _ => RunReply::Done {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            },
        };
        if argv[0] == "git" {
            let base = Path::new(&argv[2])
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            return self.table["git"].get(&base).map_or(
                RunReply::Done {
                    code: 128,
                    stdout: String::new(),
                    stderr: "fatal\n".into(),
                },
                reply,
            );
        }
        self.checks.fetch_add(1, Ordering::SeqCst);
        let mut key = argv.join(" ");
        if argv[0] == "gh" {
            let dir = env
                .unwrap_or(&[])
                .iter()
                .find(|(k, _)| k == "GH_CONFIG_DIR")
                .map_or("", |(_, v)| v.as_str());
            key = format!(
                "{key}|{}",
                Path::new(dir)
                    .file_name()
                    .map_or(String::new(), |f| f.to_string_lossy().into_owned())
            );
        }
        reply(self.table["checks"].get(&key).unwrap_or(&Value::Null))
    }
}

fn fakes() -> Fakes {
    let table =
        serde_json::from_str(&std::fs::read_to_string(fixtures().join("fakes.json")).unwrap())
            .unwrap();
    Fakes {
        table,
        checks: AtomicUsize::new(0),
    }
}

fn golden() -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixtures().join("golden.json")).unwrap()).unwrap()
}

struct Sandbox {
    _tmp: tempfile::TempDir,
    root: String,
}

fn sandbox() -> Sandbox {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    copy_tree(&fixtures().join("tree"), &Path::new(&root).join("tree"));
    Sandbox { _tmp: tmp, root }
}

fn environ(root: &str) -> Vec<(String, String)> {
    vec![
        ("HOME".into(), format!("{root}/tree/hd")),
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("GH_TOKEN".into(), "t0".into()),
        ("KEEP".into(), "1".into()),
        (
            "ARCHITECT_PROJECTS_ROOT".into(),
            format!("{root}/tree/projects"),
        ),
    ]
}

#[test]
fn profiles_cli_matches_python_goldens() {
    let sb = sandbox();
    let runner = fakes();
    let g = golden();
    let mut failed = Vec::new();
    for case in g["cases"].as_array().unwrap() {
        let work = Path::new(&sb.root).join("case");
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).unwrap();
        let path = work.join("cli-profiles.json");
        let src = fixtures().join(case["file"].as_str().unwrap());
        if src.exists() {
            std::fs::copy(&src, &path).unwrap();
        }
        let argv: Vec<String> = case["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().replace("ROOT", &sb.root))
            .collect();
        let mut full = if argv.first().map(String::as_str) == Some("--file") {
            Vec::new()
        } else {
            vec!["--file".to_owned(), path.to_string_lossy().into_owned()]
        };
        full.extend(argv.iter().cloned());
        let execs = RefCell::new(Vec::new());
        let exec = |file: &str, argv: &[String], env: &[(String, String)]| {
            let mut env: Vec<(String, String)> = env
                .iter()
                .filter(|(k, _)| k != "PATH" && k != "ARCHITECT_PROJECTS_ROOT")
                .cloned()
                .collect();
            env.sort();
            execs.borrow_mut().push(serde_json::json!({
                "path": file.replace(&sb.root, "ROOT"),
                "argv": argv.iter().map(|a| a.replace(&sb.root, "ROOT")).collect::<Vec<_>>(),
                "env": env.into_iter().map(|(k, v)| (k, Value::String(v.replace(&sb.root, "ROOT")))).collect::<serde_json::Map<_, _>>(),
            }));
            None
        };
        let opts = Options {
            checkout: None,
            environ: environ(&sb.root),
            runner: &runner,
            exec: &exec,
        };
        let out = run(&full, &opts);
        let written = std::fs::read_to_string(&path).ok();
        let before = std::fs::read_to_string(&src).ok();
        let got = serde_json::json!({
            "stdout": out.stdout.replace(&sb.root, "ROOT"),
            "stderr": out.stderr.replace(&sb.root, "ROOT"),
            "code": out.code,
            "written": if written == before { Value::Null } else { written.map_or(Value::Null, |w| Value::String(w.replace(&sb.root, "ROOT"))) },
            "exec": Value::Array(execs.into_inner()),
        });
        for k in ["stdout", "stderr", "code", "written", "exec"] {
            if got[k] != case[k] {
                failed.push(format!(
                    "{:?} [{}] {k}:\n  want {}\n  got  {}",
                    case["argv"], case["file"], case[k], got[k]
                ));
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} mismatches:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn profiles_snapshot_matches_python_goldens() {
    let sb = sandbox();
    let runner = fakes();
    let work = Path::new(&sb.root).join("snap");
    std::fs::create_dir_all(&work).unwrap();
    let path = work.join("cli-profiles.json");
    std::fs::copy(fixtures().join("cli-profiles.json"), &path).unwrap();
    let cache = SnapshotCache::default();
    let env = environ(&sb.root);
    let home = format!("{}/tree/hd", sb.root);
    let roots = vec![PathBuf::from(format!("{}/tree/projects", sb.root))];
    for (n, step) in golden()["snapshot"].as_array().unwrap().iter().enumerate() {
        if step["edit"].as_bool().unwrap() {
            // gen.py appended `delta` to the projects table; keep the file's order.
            let text = std::fs::read_to_string(&path).unwrap();
            let edited = text.replacen(
                "\"neon\": \"old\"}}",
                "\"neon\": \"old\"}, \"delta\": {\"gh\": \"work\"}}",
                1,
            );
            assert_ne!(text, edited, "the projects table moved in the fixture");
            std::fs::write(&path, edited).unwrap();
        }
        let args = SnapshotArgs {
            path: &path,
            ttl: 60,
            now: step["now"].as_f64().unwrap(),
            refresh: step["refresh"].as_bool().unwrap(),
            roots: &roots,
            runner: &runner,
            env: &env,
            home: Some(&home),
        };
        let body = cache.snapshot(&args).unwrap().replace(&sb.root, "ROOT");
        if n == 0 {
            assert_eq!(body, step["body"].as_str().unwrap(), "first snapshot bytes");
        }
        let want: Value = serde_json::from_str(step["body"].as_str().unwrap()).unwrap();
        let got: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(got, want, "snapshot at {}", step["now"]);
        assert_eq!(
            runner.checks.load(Ordering::SeqCst) as u64,
            step["checks"].as_u64().unwrap(),
            "checks run by {}",
            step["now"]
        );
    }
}

#[test]
fn profiles_golden_records_its_source() {
    assert_eq!(source_problems(&golden()), Vec::<String>::new());
    assert!(
        !source_problems(&json!({})).is_empty(),
        "a golden with no source must fail"
    );
}
