//! Parity of the four ported dashboard views against the frozen Python (#12299).
//!
//! Why: the views replace `dashboard_il.py`, `dashboard_archctx.py`,
//! `dashboard_alerts.py` and `dashboard_projects.py`; the server sends their
//! JSON text as is, so the text must match byte for byte.
//! What: each case of `tests/fixtures/views/golden_<view>.json` (recorded by
//! `gen.py` from the freeze) is written into a fresh temp root, the Rust view
//! runs with the same fakes (clock, tmux, registry, lifecycle, home), and its
//! answer (with the root written `$ROOT`) must equal the recorded `expect`;
//! a recorded `raised` must be the same `ViewsError`. Each case also proves
//! the view wrote nothing: the tree's paths, sizes, modes and mtimes are
//! unchanged.
//! Test: this file.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use trusty_architect::dashboard::views::ViewsError;
use trusty_architect::dashboard::views::{alerts, archctx, il, projects};
use trusty_architect::il::Json;
use trusty_architect::lifecycle::Row;

const NOW: f64 = 1_764_700_000.25;
const ROOT_LEN: usize = 80;

fn golden(view: &str) -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("tests/fixtures/views/golden_{view}.json"));
    let text = std::fs::read_to_string(&p).expect("golden readable");
    Json::parse(&text).expect("golden is JSON")
}

fn enc(root: &str) -> String {
    root.replace(['/', '.'], "-")
}

fn expand(s: &str, root: &str) -> String {
    s.replace("$ENCROOT", &enc(root))
        .replace("$ROOT", root)
        .replace("{AR}", "ar")
}

fn shrink(s: &str, root: &str) -> String {
    s.replace(root, "$ROOT")
        .replace(&enc(root), "$ENCROOT")
        .replace("ar-T", "{AR}-T")
}

fn materialize(root: &str, files: &Json) {
    for (rel, spec) in files.entries() {
        let p = PathBuf::from(root).join(expand(rel, root));
        if spec.get("dir").is_some() {
            std::fs::create_dir_all(&p).expect("mkdir");
            continue;
        }
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        if let Some(t) = spec.get("symlink").and_then(Json::as_str) {
            std::os::unix::fs::symlink(expand(t, root), &p).expect("symlink");
            continue;
        }
        let count = |s: &Json| {
            s.i("count")
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(0)
        };
        let data: Vec<u8> = match spec {
            Json::Str(s) => expand(s, root).into_bytes(),
            s if s.get("seq").is_some() => (0..count(s))
                .map(|i| s.s("seq").replace("{i}", &format!("{i:05}")))
                .collect::<String>()
                .into_bytes(),
            s if s.get("hex").is_some() => (0..s.s("hex").len() / 2)
                .map(|i| u8::from_str_radix(&s.s("hex")[2 * i..2 * i + 2], 16).expect("hex"))
                .collect(),
            s => s.s("repeat").repeat(count(s)).into_bytes(),
        };
        std::fs::write(&p, data).expect("write");
        if let Some(mode) = spec.i("mode") {
            let mode = u32::try_from(mode).expect("mode");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).expect("chmod");
        }
    }
}

/// Every path under `root` with its size, mode and mtime (symlinks not followed).
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u64, u32, std::time::SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let m = std::fs::symlink_metadata(&d).expect("stat");
        out.insert(
            d.clone(),
            (
                m.len(),
                m.permissions().mode(),
                m.modified().expect("mtime"),
            ),
        );
        if m.is_dir() {
            for e in std::fs::read_dir(&d).expect("readdir") {
                stack.push(e.expect("entry").path());
            }
        }
    }
    out
}

fn opt(j: Option<&Json>) -> Option<String> {
    j.and_then(Json::as_str).map(str::to_owned)
}

fn pairs(j: Option<&Json>) -> Vec<(String, String)> {
    j.map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
        .collect()
}

fn run_il(c: &Json) -> Result<String, ViewsError> {
    let env = opt(c.get("architect_session_env"));
    let inp = il::IlInputs {
        projects: pairs(c.get("projects")).into_iter().collect(),
        schedule: c.s("schedule").to_owned(),
        architect_il: opt(c.get("architect_il")),
        architect_session: il::architect_session(&|k| {
            (k == "ARCHITECT_SESSION").then(|| env.clone()).flatten()
        }),
    };
    match c.get("names") {
        Some(names) => il::fleet_il(&inp, NOW, &names.dump()),
        None => Ok(il::il(&inp, NOW)),
    }
}

fn run_projects(c: &Json) -> Result<String, ViewsError> {
    let reg = c.get("registry").cloned().unwrap_or(Json::Null);
    let rows: Vec<Row> = reg
        .arr("rows")
        .iter()
        .map(|r| Row {
            name: r.s("name").to_owned(),
            path: opt(r.get("path")),
            owner: opt(r.get("owner")),
            repo: opt(r.get("repo")),
        })
        .collect();
    let error = reg.get("error").map(|e| ViewsError {
        class: e.as_arr().unwrap_or_default()[0]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        message: e.as_arr().unwrap_or_default()[1]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    });
    let tmux = c.get("tmux").cloned().unwrap_or(Json::Null);
    let lifecycle: Vec<(String, serde_json::Value)> = c
        .get("lifecycle")
        .map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                serde_json::from_str(&v.dump()).expect("lifecycle entry"),
            )
        })
        .collect();
    let allow = pairs(c.get("allow"));
    let view = projects::ProjectsView::new(projects::ProjectsSources {
        registry: Box::new(move || error.clone().map_or_else(|| Ok(rows.clone()), Err)),
        allow: Box::new(move || allow.clone()),
        tmux: Box::new(move |args| {
            assert_eq!(args, ["list-panes", "-a", "-F", projects::TMUX_FMT]);
            match tmux.as_str() {
                Some(_) => projects::TmuxOutcome::Failed,
                None => projects::TmuxOutcome::Ran {
                    code: i32::try_from(tmux.i("code").unwrap_or(0)).unwrap_or(0),
                    stdout: tmux.s("stdout").as_bytes().to_vec(),
                },
            }
        }),
        lifecycle: Box::new(move || Ok(lifecycle.clone())),
        clock: Box::new(|| NOW),
        home: c.s("home").to_owned(),
    });
    view.get(
        &c.get("sess_ids")
            .map_or_else(|| "{}".to_owned(), Json::dump),
    )
}

fn run(view: &str, c: &Json) -> Result<String, ViewsError> {
    match view {
        "il" => run_il(c),
        "archctx" => {
            archctx::architect_ctx(c.s("projects_dir"), c.get("root").and_then(Json::as_str))
        }
        "alerts" => {
            let state = format!("{}/.trusty-mpm/datg/state.json", c.s("il_project"));
            let now = match c.get("now") {
                Some(Json::Float(f)) => *f,
                other => other.and_then(Json::as_i64).unwrap_or(0) as f64,
            };
            alerts::build(Ok(&state), c.s("inbox"), c.s("since"), now)
        }
        "projects" => run_projects(c),
        other => panic!("unknown view {other}"),
    }
}

/// Expands `$ROOT`/`$ENCROOT`/`{AR}` in every string of a case's call.
fn expand_json(j: &Json, root: &str) -> Json {
    match j {
        Json::Str(s) => Json::Str(expand(s, root)),
        Json::Arr(a) => Json::Arr(a.iter().map(|x| expand_json(x, root)).collect()),
        Json::Obj(o) => Json::Obj(
            o.iter()
                .map(|(k, v)| (expand(k, root), expand_json(v, root)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn check(view: &str) {
    let g = golden(view);
    assert_eq!(g.s("view"), view);
    let cases = g.arr("cases");
    assert!(!cases.is_empty(), "{view}: no cases");
    let mut failed = Vec::new();
    for case in cases {
        let name = case.s("name");
        let dir = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("canonical root");
        let base_len = base.to_string_lossy().chars().count();
        assert!(base_len + 2 <= ROOT_LEN, "temp root too long to pad");
        // gen.py pads its root to ROOT_LEN too, so a message cut at 120 cuts at one place.
        let root = base.join("r".repeat(ROOT_LEN - base_len - 1));
        std::fs::create_dir(&root).expect("padded root");
        let root_s = root.to_string_lossy().into_owned();
        materialize(&root_s, case.get("files").expect("files"));
        let before = snapshot(&root);
        let got = run(view, &expand_json(case.get("call").expect("call"), &root_s));
        assert_eq!(
            before,
            snapshot(&root),
            "{view}/{name}: the view changed the tree"
        );
        let want = case.get("expect").expect("expect");
        let ok = match (&got, want.get("raised")) {
            (Err(e), Some(r)) => shrink(&e.to_string(), &root_s) == r.as_str().unwrap_or_default(),
            (Ok(text), None) => Some(shrink(text, &root_s).as_str()) == want.as_str(),
            _ => false,
        };
        if !ok {
            failed.push(format!(
                "{view}/{name}:\n  got  {got:?}\n  want {}",
                want.dump()
            ));
        }
    }
    assert!(
        failed.is_empty(),
        "{} case(s) differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn il_matches_python_goldens() {
    check("il");
}

#[test]
fn archctx_matches_python_goldens() {
    check("archctx");
}

#[test]
fn alerts_matches_python_goldens() {
    check("alerts");
}

#[test]
fn projects_matches_python_goldens() {
    check("projects");
}

#[test]
fn goldens_record_the_frozen_source() {
    for view in ["il", "archctx", "alerts", "projects"] {
        let g = golden(view);
        let src = g.get("source").expect("source");
        assert_eq!(src.s("repo"), "architect");
        assert_eq!(src.s("commit").len(), 40, "{view}: full freeze sha");
        let scripts = src.get("scripts").expect("scripts");
        let want = format!("dashboard_{view}.py");
        assert!(scripts.get(&want).is_some(), "{view}: {want} recorded");
    }
}
