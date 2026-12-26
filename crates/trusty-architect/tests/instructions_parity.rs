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
use trusty_architect::instructions::{Options, intake_line, run};
use trusty_architect::{Clock, FakeClock};

mod open_cases;

/// The list of steps not compared with Python (`fixtures/open_cases/`).
const OPEN: &str = "14222-instructions";
/// The listed case whose recording is out of date, not absent.
const SWAPPED: &str = "missing-sources-text";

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

/// Named difference, "missing sources text": the golden predates the script's
/// `ed5ef9b910`, which reworded this one refusal. The port prints
/// [`NO_SOURCES`] (copied from the script, not a recording), so this text is
/// listed as [`SWAPPED`] and not counted as compared. Once the goldens are
/// recorded again (README there) no step holds it and the entry is dead.
const NO_SOURCES_RECORDED: &str =
    "instructions: an instruction needs at least one cited source (IN-6)\n";
const NO_SOURCES: &str = "instructions: missing field sources: an instruction needs at least one cited source (IN-6); run `instructions.py create --help` for the spec and an example\n";

/// Whether the recorded stderr of `step` is the out-of-date text.
fn is_swapped(step: &Value) -> bool {
    step["stderr"] == NO_SOURCES_RECORDED
}

/// The stderr the port owes golden `step`.
fn want_stderr(step: &Value) -> String {
    if is_swapped(step) {
        return NO_SOURCES.to_owned();
    }
    step["stderr"].as_str().expect("err").to_owned()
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
            want_stderr(step),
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
    // Command lines and hook lines whose whole output is a recording.
    let compared = steps(&goldens())
        .iter()
        .filter(|s| !s["argv"].is_null() || !s["line"].is_null())
        .filter(|s| !is_swapped(s))
        .count();
    assert_eq!(compared, 83, "steps compared with Python");
}

/// What a step does, in the form the goldens and the generator share.
fn shape(step: &Value) -> Value {
    // The generator lists a command as its bare argument list.
    if step.is_array() {
        return serde_json::json!(["argv", step]);
    }
    ["argv", "write", "remove", "copy"]
        .into_iter()
        .find(|k| !step[*k].is_null())
        .map_or_else(
            || serde_json::json!(["line"]),
            |k| serde_json::json!([k, step[k]]),
        )
}

/// #14222: prints the steps not compared with Python, and keeps their list
/// true: the goldens hold every generator step but the listed ones, in order.
#[test]
fn instructions_open_cases_are_exactly_the_unrecorded_steps() {
    let open = open_cases::load(OPEN);
    open_cases::announce(&open);
    let g = goldens();
    let recorded: Vec<Value> = steps(&g).iter().map(shape).collect();
    let made = open_cases::generator_cases("instructions/gen_goldens.py");
    let made: Vec<(&str, Value)> = made
        .as_array()
        .expect("steps")
        .iter()
        .map(|s| (s[0].as_str().unwrap_or(""), shape(&s[1])))
        .collect();
    for c in &open {
        let of_case: Vec<&Value> = made
            .iter()
            .filter(|(n, _)| *n == c.name)
            .map(|(_, s)| s)
            .collect();
        assert!(!of_case.is_empty(), "{}: no such generator step", c.name);
        assert!(
            c.name == SWAPPED || !of_case.iter().all(|s| recorded.contains(s)),
            "{} has a recording: delete its line",
            c.name
        );
    }
    let listed = |name: &str| open.iter().any(|c| c.name == name);
    assert_eq!(
        steps(&g).iter().filter(|s| is_swapped(s)).count(),
        usize::from(listed(SWAPPED)),
        "{SWAPPED} is listed exactly while its recorded text is out of date"
    );
    let owed: Vec<&Value> = made
        .iter()
        .filter(|(n, _)| *n == SWAPPED || !listed(n))
        .map(|(_, s)| s)
        .collect();
    for (n, want) in owed.iter().enumerate() {
        assert_eq!(
            recorded.get(n),
            Some(*want),
            "generator step {n} is neither recorded here nor listed"
        );
    }
    assert_eq!(recorded.len(), owed.len(), "a recorded step has no source");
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

/// #14222: every golden step a writer verb refuses leaves each file as it was.
/// `instructions_steps_match_python_goldens` compares the exit codes.
#[test]
fn instructions_refused_golden_steps_leave_every_file_unchanged() {
    let g = goldens();
    let w = World::new(&g);
    let env = |k: &str| w.env(k);
    let o = opts(&w, &g, &env);
    let mut refused = std::collections::BTreeSet::new();
    for (n, step) in steps(&g).iter().enumerate() {
        let verb = step["argv"][0].as_str().unwrap_or("");
        let writer = !matches!(verb, "" | "next" | "show" | "verify" | "check" | "intake");
        let before = (writer && step["code"] != 0).then(|| w.snapshot());
        let _ = play(&w, &o, n, step);
        if let Some(before) = before {
            assert_eq!(before, w.snapshot(), "step {n} {verb} changed a file");
            refused.insert(verb);
        }
    }
    assert_eq!(
        refused.into_iter().collect::<Vec<_>>(),
        [
            "adr-link",
            "amend",
            "apply-action",
            "create",
            "dispose",
            "reclassify",
            "supersede"
        ],
        "each writer verb is refused at least once"
    );
}

/// The uuid of the turn [`add_turn`] writes.
const ADDED: &str = "00000000-0000-4000-8000-0000000000aa";

/// Appends one made-up user turn to the world's transcript; returns its ref.
fn add_turn(w: &World, g: &Value, content: &str, compact: bool) -> String {
    let s1 = g["s1"].as_str().expect("s1");
    let file = w.path(&format!("transcripts/{{PROJ}}/{s1}.jsonl"));
    let mut body = std::fs::read_to_string(&file).expect("transcript");
    let row = serde_json::json!({
        "type": "user", "uuid": ADDED, "timestamp": "2026-01-16T12:30:00Z", "sessionId": s1,
        "isCompactSummary": compact, "message": {"role": "user", "content": content},
    });
    body.push_str(&format!("{row}\n"));
    std::fs::write(&file, body).expect("transcript");
    format!("claude:{s1}#{ADDED}")
}

/// #14222: `create` refuses a source with an unknown channel or role, and one
/// that cites the harness's compaction summary: exit 2 (the script's
/// `Refused`), no file changed. No recording yet: `gen_goldens.py` holds the steps.
#[test]
fn instructions_source_refusals_leave_every_file_unchanged() {
    let g = goldens();
    let words = "Always keep the build log beside the change it belongs to.";
    for (channel, role, compact, want) in [
        (
            "slack",
            "origin",
            false,
            "source 1: cite.channel 'slack' must be one of chat, pane, dashboard, palace",
        ),
        (
            "chat",
            "boss",
            false,
            "source 1: role 'boss' must be one of origin, sharpens, confirms",
        ),
        ("chat", "origin", true, "s1: owner_turn: compaction summary"),
    ] {
        let w = World::new(&g);
        let r = add_turn(&w, &g, words, compact);
        let spec = serde_json::json!({
            "title": "Build logs", "text": words, "scope": "fleet",
            "applies_when": "every build", "can_be_marked_done": false,
            "sources": [{"cite": {"channel": channel, "ref": r, "ts": "2026-01-16T12:30:00Z"},
                         "quote": words, "role": role}],
        });
        let before = w.snapshot();
        let spec = spec.to_string();
        let args = ["create", "--json", spec.as_str()].map(str::to_owned);
        let out = run_in(&w, &g, &args);
        assert_eq!(out.code, 2, "{channel} {role} {compact}: {out:?}");
        assert!(out.stderr.contains(want), "{out:?}");
        assert_eq!(before, w.snapshot(), "{channel} {role} {compact}");
    }
}

/// #14222: a pasted shell transcript holding a `?` is no question, so
/// `dispose` files it (the script's `SHELL_TURN`). No recording yet:
/// `gen_goldens.py` holds the step.
#[test]
fn instructions_dispose_files_a_shell_transcript() {
    let g = goldens();
    let w = seeded(&g);
    let shell = "<bash-input>lint --all</bash-input>\n<bash-stdout>no findings; rerun with --fix?</bash-stdout>";
    let r = add_turn(&w, &g, shell, false);
    let args = [
        "dispose",
        r.as_str(),
        "--as",
        "throwaway",
        "--note",
        "shell output",
    ]
    .map(str::to_owned);
    let out = run_in(&w, &g, &args);
    assert_eq!(
        (out.code, out.stdout.as_str()),
        (0, "{\"disposed\": 1}\n"),
        "{out:?}"
    );
    let rows =
        std::fs::read_to_string(w.path("local/instructions/dispositions.jsonl")).expect("rows");
    let last: Value = serde_json::from_str(rows.lines().last().expect("a row")).expect("json");
    assert_eq!(last["ref"], r.as_str());
}

/// `instructions.py`'s `Ctx.lock()`: append-open, then a blocking `LOCK_EX`.
/// It holds the lock until a stdin line, then registers a code under it.
const PY_HOLDS: &str = r#"
import fcntl, sys
f = open(sys.argv[1], "a")
fcntl.flock(f, fcntl.LOCK_EX)
print("held", flush=True)
sys.stdin.readline()
with open(sys.argv[2], "a", encoding="utf-8") as r:
    r.write('{"id": "IN00ee", "title": "Held", "scope": "fleet", "created": "2026-01-18T00:00:00Z"}\n')
f.close()
"#;

/// Probes the lock without waiting, then waits for it and prints the registry.
const PY_WAITS: &str = r#"
import fcntl, sys
f = open(sys.argv[1], "a")
try:
    fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
    print("free", flush=True)
except BlockingIOError:
    print("busy", flush=True)
    fcntl.flock(f, fcntl.LOCK_EX)
with open(sys.argv[2], encoding="utf-8") as r:
    print(r.read(), end="", flush=True)
"#;

/// Starts `script` on the world's lock and registry; fails without python3.
fn python(w: &World, script: &str) -> std::process::Child {
    use std::process::{Command, Stdio};
    let dir = w.path("local/instructions");
    std::fs::create_dir_all(&dir).expect("dir");
    Command::new("python3")
        .args(["-I", "-c", script])
        .arg(dir.join(".lock"))
        .arg(dir.join("registry.jsonl"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("this test needs python3 on PATH to prove the shared lock")
}

/// #14222: `create` waits while Python holds `instructions/.lock`, and then
/// sees the code Python registered under it.
#[test]
fn instructions_create_waits_for_python() {
    use std::io::{BufRead, BufReader, Write};
    let g = goldens();
    let w = World::new(&g);
    let args = golden_args(&w, &g, "create");
    let mut py = python(&w, PY_HOLDS);
    let mut line = String::new();
    BufReader::new(py.stdout.take().expect("stdout"))
        .read_line(&mut line)
        .expect("read");
    assert_eq!(line, "held\n");
    let out = std::thread::scope(|s| {
        let create = s.spawn(|| run_in(&w, &g, &args));
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!create.is_finished(), "create ran past Python's lock");
        let mut stdin = py.stdin.take().expect("stdin");
        stdin.write_all(b"go\n").expect("release");
        create.join().expect("create")
    });
    assert!(py.wait().expect("python").success());
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("\"code\": \"IN00ef\""), "{out:?}");
}

/// A clock whose first reading reports `entered` and then waits for `go`.
struct HeldClock {
    now: f64,
    entered: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Clock for HeldClock {
    fn now_unix(&self) -> f64 {
        if let Some(tx) = self.entered.lock().expect("entered").take() {
            tx.send(()).expect("the test waits");
            // A dropped sender (a failed test) releases the writer too.
            let _ = self.go.lock().expect("go").recv();
        }
        self.now
    }

    fn sleep(&self, _: std::time::Duration) {}
}

/// #14222: Python waits while `create` holds `instructions/.lock`, and then
/// reads the row `create` registered. The clock stops `create` at its first
/// time stamp, which it takes under the lock; Python's probe proves that.
#[test]
fn python_waits_for_instructions_create() {
    use std::io::{BufRead, BufReader, Read};
    use std::sync::{Mutex, mpsc};
    let g = goldens();
    let w = World::new(&g);
    let args = golden_args(&w, &g, "create");
    let (out, first, rest) = std::thread::scope(|s| {
        let (entered, inside) = mpsc::channel();
        let (release, go) = mpsc::channel();
        let (w, g, args) = (&w, &g, &args);
        let create = s.spawn(move || {
            let env = |k: &str| w.env(k);
            let mut o = opts(w, g, &env);
            o.clock = Arc::new(HeldClock {
                now: o.clock.now_unix(),
                entered: Mutex::new(Some(entered)),
                go: Mutex::new(go),
            });
            run(args, &mut std::io::empty(), &o)
        });
        inside.recv().expect("create reached its first time stamp");
        let mut py = python(w, PY_WAITS);
        let mut lines = BufReader::new(py.stdout.take().expect("stdout"));
        let (mut first, mut rest) = (String::new(), String::new());
        lines.read_line(&mut first).expect("read");
        release.send(()).expect("release");
        let out = create.join().expect("create");
        lines.read_to_string(&mut rest).expect("registry");
        assert!(py.wait().expect("python").success(), "{first}{rest}");
        (out, first, rest)
    });
    assert_eq!(first, "busy\n", "Python took a lock `create` should hold");
    assert_eq!(out.code, 0, "{out:?}");
    assert!(rest.starts_with("{\"id\": \"IN0000\""), "{rest}");
}
