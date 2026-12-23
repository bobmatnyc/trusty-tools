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

/// Runs golden step `n` on `w`; the difference from the golden, if any.
fn play(w: &World, o: &Options<'_>, n: usize, step: &Value) -> Option<String> {
    if let Some(argv) = step["argv"].as_array() {
        let args: Vec<String> = argv
            .iter()
            .map(|a| w.unscrub(a.as_str().expect("arg")))
            .collect();
        let out = run(&args, &mut std::io::empty(), o);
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
        return (got != want)
            .then(|| format!("step {n} {:?}\n  want {want:?}\n  got  {got:?}", argv));
    } else if let Some(rel) = step["write"].as_str() {
        w.write(rel, step["content"].as_str().expect("content"));
    } else if let Some(rel) = step["remove"].as_str() {
        std::fs::remove_file(w.path(rel)).expect("remove");
    } else if let Some(from) = step["copy"].as_str() {
        w.copy(from, step["to"].as_str().expect("to"));
    } else {
        let got = w.scrub(&intake_line(o).unwrap_or_else(|e| format!("error: {e}")));
        if got != step["line"].as_str().expect("line") {
            return Some(format!(
                "step {n} line\n  want {:?}\n  got  {got:?}",
                step["line"]
            ));
        }
    }
    None
}

fn steps(g: &Value) -> &Vec<Value> {
    g["steps"].as_array().expect("steps")
}

/// Runs every golden step on a fresh world; returns one line per difference.
fn replay(g: &Value) -> Vec<String> {
    let w = World::new(g);
    let env = |k: &str| w.env(k);
    let o = opts(&w, g, &env);
    let mut diffs: Vec<String> = steps(g)
        .iter()
        .enumerate()
        .filter_map(|(n, step)| play(&w, &o, n, step))
        .collect();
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

/// Every file and folder under `dir`, relative, sorted.
fn listing(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let p = e.path();
            out.push(
                p.strip_prefix(dir)
                    .expect("inside")
                    .to_string_lossy()
                    .into_owned(),
            );
            if p.is_dir() {
                stack.push(p);
            }
        }
    }
    out.sort();
    out
}

/// The binary with an empty environment plus `env`, run in `cwd`.
fn bare_binary(cwd: &Path, args: &[&str], env: &[(&str, PathBuf)]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-instructions"))
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .current_dir(cwd)
        .output()
        .expect("binary runs")
}

/// #12073: outside a checkout the binary refuses before any file or lock,
/// with or without the path overrides (schemas and ADRs still need it).
#[test]
fn instructions_binary_refuses_outside_a_checkout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let t = tmp.path();
    assert!(
        trusty_architect::writers::find_checkout(t).is_none(),
        "the temp dir must sit outside any checkout"
    );
    let refusal = "instructions.py: no Architect checkout (ARCHITECT.md) at or above \
                   the working directory\n";
    let overrides = [
        ("DASHBOARD_ROOT", t.join("q")),
        ("INSTRUCTIONS_DIR", t.join("i")),
        ("INSTRUCTIONS_TRANSCRIPTS", t.join("tr")),
        ("INSTRUCTIONS_INBOX", t.join("inbox.jsonl")),
        ("ARCHITECT_REPO", t.join("repo")),
    ];
    for env in [&[][..], &overrides[..]] {
        for args in [
            &["next"][..],
            &["create", "--json", "{}"][..],
            &[
                "dispose",
                "--through",
                "2026-01-01T00:00:00Z",
                "--note",
                "x",
            ][..],
        ] {
            let out = bare_binary(t, args, env);
            assert_eq!(out.status.code(), Some(1), "{args:?} {env:?}: exit code");
            assert_eq!(String::from_utf8_lossy(&out.stderr), refusal, "{args:?}");
            assert!(out.stdout.is_empty(), "{args:?}: stdout");
            assert_eq!(
                listing(t),
                Vec::<String>::new(),
                "{args:?}: no file or lock"
            );
        }
    }
}

/// #12073: below a checkout the defaults resolve into it, and an override
/// still wins.
#[test]
fn instructions_binary_defaults_into_the_checkout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::write(root.join("ARCHITECT.md"), "synthetic checkout marker\n").expect("marker");
    for (dir, id) in [("local/instructions", "IN0007"), ("other", "IN0010")] {
        std::fs::create_dir_all(root.join(dir)).expect("dir");
        std::fs::write(
            root.join(dir).join("registry.jsonl"),
            format!("{{\"id\": \"{id}\"}}\n"),
        )
        .expect("registry");
    }
    let cwd = root.join("proj/sub");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let out = bare_binary(&cwd, &["next"], &[]);
    assert_eq!(out.status.code(), Some(0), "default: {out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "IN0008\n", "default");
    let out = bare_binary(&cwd, &["next"], &[("INSTRUCTIONS_DIR", root.join("other"))]);
    assert_eq!(out.status.code(), Some(0), "override: {out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "IN0011\n", "override");
    assert_eq!(listing(&cwd), Vec::<String>::new(), "nothing under the cwd");
}

/// A world after every golden step before the first `apply-action`, when
/// IN0005 carries a new owner action `adr` for the Architect repo.
fn seeded(g: &Value) -> World {
    let w = World::new(g);
    let env = |k: &str| w.env(k);
    let o = opts(&w, g, &env);
    for (n, step) in steps(g).iter().enumerate() {
        if step["argv"][0] == "apply-action" {
            break;
        }
        let _ = play(&w, &o, n, step);
    }
    w
}

/// The arguments of golden steps whose verb is `verb` and that exited 0.
fn golden_args(w: &World, g: &Value, verb: &str) -> Vec<String> {
    let step = steps(g)
        .iter()
        .find(|s| {
            s["argv"][0] == verb
                && s["code"] == 0
                && !s["argv"]
                    .as_array()
                    .expect("argv")
                    .contains(&"--dry-run".into())
        })
        .expect("a golden step");
    step["argv"]
        .as_array()
        .expect("argv")
        .iter()
        .map(|a| w.unscrub(a.as_str().expect("arg")))
        .collect()
}

fn run_in(w: &World, g: &Value, args: &[String]) -> trusty_architect::instructions::Outcome {
    let env = |k: &str| w.env(k);
    run(args, &mut std::io::empty(), &opts(w, g, &env))
}

/// Whether `dir` (mode 0o500) still refuses a new file; false under root.
#[cfg(unix)]
fn read_only(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    let probe = dir.join(".probe");
    match std::fs::write(&probe, "") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            eprintln!("skipped: {} is writable at 0o500 (root)", dir.display());
            false
        }
        Err(_) => true,
    }
}

#[cfg(unix)]
fn writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).expect("chmod back");
}

/// #12283: a registry whose last row lost its newline keeps that row, its
/// code stays burned, and the next record lands on a line of its own.
#[test]
fn instructions_registry_row_survives_a_torn_tail() {
    let g = goldens();
    let w = World::new(&g);
    let torn = "{\"id\": \"IN00ee\", \"title\": \"a whole row\"}";
    w.write("local/instructions/registry.jsonl", torn);
    let out = run_in(&w, &g, &golden_args(&w, &g, "create"));
    assert_eq!(out.code, 0, "{out:?}");
    let body = std::fs::read_to_string(w.path("local/instructions/registry.jsonl")).expect("reg");
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.first(), Some(&torn), "the torn line is kept whole");
    let last: Value = serde_json::from_str(lines.last().expect("a row")).expect("last row is JSON");
    assert_eq!(last["id"], "IN00ef", "the new record's row");
    assert!(body.ends_with('\n'), "the file ends clean");
}

/// #12283: a registry that cannot be read (half a row, bytes that are not
/// UTF-8, no read permission) stops `create` with exit 1, as the prototype's
/// uncaught exception does, and writes no record or registry row.
#[test]
fn instructions_unreadable_registry_fails_closed() {
    let g = goldens();
    let seeds: [(&str, &[u8]); 3] = [
        ("half row", b"{\"id\": \"IN00ee\", \"title\": \"half a ro"),
        ("not utf-8", b"{\"id\": \"IN00ee\", \"title\": \"caf\xc3"),
        ("no read", b"{\"id\": \"IN00ee\"}\n"),
    ];
    for (name, seed) in seeds {
        let w = World::new(&g);
        let reg = w.path("local/instructions/registry.jsonl");
        std::fs::create_dir_all(reg.parent().expect("parent")).expect("mkdir");
        std::fs::write(&reg, seed).expect("seed");
        if name == "no read" && !unreadable(&reg) {
            continue;
        }
        let out = run_in(&w, &g, &golden_args(&w, &g, "create"));
        readable(&reg);
        assert_eq!(out.code, 1, "{name}: {out:?}");
        assert_eq!(std::fs::read(&reg).expect("reg"), seed, "{name}: registry");
        assert!(
            !w.path("local/owner-queue/instructions/IN0000.json")
                .exists(),
            "{name}: no record"
        );
    }
}

/// Mode 0o000 on `file`; false (and a skip note) when it stays readable (root).
fn unreadable(file: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        if std::fs::read(file).is_err() {
            return true;
        }
    }
    eprintln!(
        "skipped: {} stays readable (root or not unix)",
        file.display()
    );
    false
}

fn readable(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    }
    #[cfg(not(unix))]
    let _ = file;
}

/// #12283: the draft ADR's INDEX row lands on its own line after a torn
/// row, and after a stale partial INDEX.md that `ensure_layout` keeps.
#[test]
fn instructions_adr_row_survives_a_torn_index() {
    let g = goldens();
    let head = "# ADR Index — All Decisions\n\n| # | Title | Status | One-line decision | Scope |\n|---|---|---|---|---|\n";
    let row = "| [0001](0001-full-suite-before-push.md) | Full suite before push | Proposed | Draft from instruction IN0005. | Project-wide |\n";
    for seed in [
        format!("{head}| [0000](0000-x.md) | Torn | Prop"),
        "# ADR Index — All Dec".to_owned(),
    ] {
        let w = seeded(&g);
        w.write("repo/docs/adr/INDEX.md", &seed);
        let args = ["apply-action", "IN0005", "--reply", "drafted"].map(str::to_owned);
        let out = run_in(&w, &g, &args);
        assert_eq!(out.code, 0, "{out:?}");
        let index = std::fs::read_to_string(w.path("repo/docs/adr/INDEX.md")).expect("index");
        assert_eq!(index, format!("{seed}\n{row}"), "seed {seed:?}");
        assert_eq!(
            listing(&w.path("repo/docs/adr")),
            [
                "0001-full-suite-before-push.md",
                "INDEX.md",
                "README.md",
                "template.md"
            ],
            "no temp file left"
        );
    }
}

/// #12283: an unwritable instructions folder fails the write with no
/// partial registry, log or record.
#[cfg(unix)]
#[test]
fn instructions_unwritable_dir_fails_closed() {
    let g = goldens();
    let w = World::new(&g);
    let dir = w.path("local/instructions");
    std::fs::create_dir_all(&dir).expect("dir");
    if !read_only(&dir) {
        writable(&dir);
        return;
    }
    let out = run_in(&w, &g, &golden_args(&w, &g, "create"));
    let left = listing(&dir);
    writable(&dir);
    assert_ne!(out.code, 0, "{out:?}");
    assert_eq!(left, Vec::<String>::new(), "no partial file");
    assert!(
        !w.path("local/owner-queue/instructions/IN0000.json")
            .exists(),
        "no record"
    );
}

/// #12283: when the record write fails, the draft ADR is removed again and
/// no INDEX row is written.
#[cfg(unix)]
#[test]
fn instructions_draft_is_rolled_back_when_the_store_write_fails() {
    let g = goldens();
    let w = seeded(&g);
    let coll = w.path("local/owner-queue/instructions");
    if !read_only(&coll) {
        writable(&coll);
        return;
    }
    let args = ["apply-action", "IN0005", "--reply", "drafted"].map(str::to_owned);
    let out = run_in(&w, &g, &args);
    writable(&coll);
    assert_ne!(out.code, 0, "{out:?}");
    let adr = w.path("repo/docs/adr");
    assert!(
        !listing(&adr).iter().any(|f| f.starts_with("0001-")),
        "the draft is removed: {:?}",
        listing(&adr)
    );
    let index = std::fs::read_to_string(adr.join("INDEX.md")).unwrap_or_default();
    assert!(!index.contains("[0001]"), "no INDEX row: {index:?}");
}
