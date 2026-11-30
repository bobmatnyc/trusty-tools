//! #12283: the instructions port against the Python goldens.
//!
//! `tests/fixtures/instructions/goldens.json` is what `instructions.py` (and
//! through it `instructions_adr.py`, `instructions_intake.py`,
//! `instructions_verify.py`) printed and wrote for a synthetic world; the
//! README there holds the generator command. Each step runs here on a fresh
//! copy of that world, and the files left at the end are compared too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::instructions::{Options, intake_line, run};

fn goldens() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/instructions/goldens.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("goldens.json"))
        .expect("goldens.json is JSON")
}

struct World {
    _tmp: tempfile::TempDir,
    root: String,
    proj: String,
}

impl World {
    fn new(g: &Value) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_string_lossy().into_owned();
        let proj = root.replace(['/', '.'], "-");
        let w = Self {
            _tmp: tmp,
            root,
            proj,
        };
        for (rel, body) in g["initial"].as_object().expect("initial") {
            w.write(rel, body.as_str().expect("text"));
        }
        let s1 = g["s1"].as_str().expect("s1");
        w.copy(
            &format!("transcripts-src/{s1}.jsonl"),
            &format!("transcripts/{{PROJ}}/{s1}.jsonl"),
        );
        w
    }

    fn unscrub(&self, t: &str) -> String {
        t.replace("{PROJ}", &self.proj).replace("<W>", &self.root)
    }

    fn scrub(&self, t: &str) -> String {
        t.replace(&self.proj, "{PROJ}").replace(&self.root, "<W>")
    }

    fn path(&self, rel: &str) -> PathBuf {
        Path::new(&self.root).join(self.unscrub(rel))
    }

    fn write(&self, rel: &str, body: &str) {
        let p = self.path(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(p, self.unscrub(body)).expect("write");
    }

    fn copy(&self, from: &str, to: &str) {
        let to = self.path(to);
        std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
        std::fs::copy(self.path(from), to).expect("copy");
    }

    fn env(&self, k: &str) -> Option<String> {
        let r = &self.root;
        Some(match k {
            "DASHBOARD_ROOT" => format!("{r}/local/owner-queue"),
            "INSTRUCTIONS_TRANSCRIPTS" => format!("{r}/transcripts"),
            "INSTRUCTIONS_INBOX" => format!("{r}/inbox/mcp-messages.jsonl"),
            "ARCHITECT_REPO" => format!("{r}/repo"),
            "HOME" => format!("{r}/home"),
            _ => return None,
        })
    }

    fn snapshot(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let mut stack = vec![PathBuf::from(&self.root)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
                let p = e.path();
                let rel = p
                    .strip_prefix(&self.root)
                    .expect("inside")
                    .to_string_lossy()
                    .into_owned();
                if p.is_dir() {
                    stack.push(p);
                } else if e.file_name() != ".lock" && !rel.starts_with("transcripts/") {
                    out.insert(
                        rel,
                        self.scrub(&std::fs::read_to_string(&p).expect("text file")),
                    );
                }
            }
        }
        out
    }
}

fn opts<'a>(w: &World, g: &Value, env: &'a dyn Fn(&str) -> Option<String>) -> Options<'a> {
    let now = chrono::DateTime::parse_from_rfc3339(g["now"].as_str().expect("now"))
        .expect("now")
        .timestamp();
    let projects = g["projects"]
        .as_array()
        .expect("projects")
        .iter()
        .map(|p| {
            (
                p[0].as_str().expect("name").to_owned(),
                p[1].as_str().map(|x| w.unscrub(x)),
            )
        })
        .collect();
    Options {
        checkout: PathBuf::from(&w.root),
        env,
        clock: Arc::new(FakeClock::new(now as f64)),
        owner: g["owner"].as_str().expect("owner").to_owned(),
        projects,
    }
}

/// Runs every golden step on a fresh world; returns one line per difference.
fn replay(g: &Value) -> Vec<String> {
    let w = World::new(g);
    let env = |k: &str| w.env(k);
    let o = opts(&w, g, &env);
    let mut diffs = Vec::new();
    for (n, step) in g["steps"].as_array().expect("steps").iter().enumerate() {
        if let Some(argv) = step["argv"].as_array() {
            let args: Vec<String> = argv
                .iter()
                .map(|a| w.unscrub(a.as_str().expect("arg")))
                .collect();
            let out = run(&args, &mut std::io::empty(), &o);
            let got = (
                i64::from(out.code),
                w.scrub(&out.stdout),
                w.scrub(&out.stderr),
            );
            let want = (
                step["code"].as_i64().expect("code"),
                step["stdout"].as_str().expect("out").to_owned(),
                step["stderr"].as_str().expect("err").to_owned(),
            );
            if got != want {
                diffs.push(format!(
                    "step {n} {:?}\n  want {want:?}\n  got  {got:?}",
                    argv
                ));
            }
        } else if let Some(rel) = step["write"].as_str() {
            w.write(rel, step["content"].as_str().expect("content"));
        } else if let Some(rel) = step["remove"].as_str() {
            std::fs::remove_file(w.path(rel)).expect("remove");
        } else if let Some(from) = step["copy"].as_str() {
            w.copy(from, step["to"].as_str().expect("to"));
        } else {
            let got = w.scrub(&intake_line(&o).unwrap_or_else(|e| format!("error: {e}")));
            if got != step["line"].as_str().expect("line") {
                diffs.push(format!(
                    "step {n} line\n  want {:?}\n  got  {got:?}",
                    step["line"]
                ));
            }
        }
    }
    let want: BTreeMap<String, String> = g["final"]
        .as_object()
        .expect("final")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("text").to_owned()))
        .collect();
    let got = w.snapshot();
    for k in want
        .keys()
        .chain(got.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        if want.get(k) != got.get(k) {
            diffs.push(format!(
                "file {k}\n  want {:?}\n  got  {:?}",
                want.get(k),
                got.get(k)
            ));
        }
    }
    diffs
}

#[test]
fn instructions_steps_match_python_goldens() {
    let diffs = replay(&goldens());
    assert!(
        diffs.is_empty(),
        "{} differences:\n{}",
        diffs.len(),
        diffs.join("\n")
    );
}

#[test]
fn instructions_cli_refuses_a_bad_command_line() {
    let g = goldens();
    let w = World::new(&g);
    let env = |k: &str| w.env(k);
    let o = opts(&w, &g, &env);
    for args in [
        vec!["nope"],
        vec!["show"],
        vec!["create"],
        vec!["dispose", "--as", "maybe", "x"],
        vec!["--root"],
    ] {
        let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        let out = run(&args, &mut std::io::empty(), &o);
        assert_eq!(out.code, 2, "{args:?}: {out:?}");
        assert!(
            out.stderr.starts_with("instructions: error: "),
            "{args:?}: {out:?}"
        );
    }
    let out = run(
        &["migrate".to_owned(), "--dry-run".to_owned()],
        &mut std::io::empty(),
        &o,
    );
    assert_eq!(out.code, 2, "{out:?}");
}
