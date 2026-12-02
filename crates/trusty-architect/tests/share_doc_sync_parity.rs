//! W3g (#12296): the `doc_sync.py` port against the frozen script's goldens.
//!
//! What: each case in `tests/fixtures/share/doc_sync_cases.json` seeds a temp
//! checkout, runs its steps (a command line through
//! `share::doc_sync::cli::run`, or a file write or removal between them) at
//! the generator's fixed clock and pandoc stub, and compares stdout, stderr,
//! the exit code and every file left behind with what the script did. A
//! traceback is compared by its last line (`doc_sync: <Kind>: <text>`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use trusty_architect::share::doc_sync::cli::{run, shadow, shadow_dir};
use trusty_architect::share::doc_sync::{DocSync, DocSyncError};

const NOW: &str = "2026-11-01T12:00:00Z";

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/share")
        .join(name);
    serde_json::from_str(&fs::read_to_string(p).expect("fixture readable"))
        .expect("fixture is JSON")
}

fn seed(root: &Path, files: &Value, tmp: &str) {
    for (rel, content) in files.as_object().expect("files") {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(&p, content.as_str().expect("text").replace("<TMP>", tmp)).expect("seed");
    }
}

fn snapshot(root: &Path, tmp: &str) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, tmp: &str, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, tmp, out);
            } else {
                let rel = p.strip_prefix(root).expect("under root");
                let text =
                    String::from_utf8_lossy(&fs::read(&p).expect("read")).replace(tmp, "<TMP>");
                out.insert(rel.to_string_lossy().into_owned(), text);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, tmp, &mut out);
    out
}

fn pandoc_stub(mode: &str) -> impl Fn(&[String]) -> std::io::Result<i32> + '_ {
    move |_cmd: &[String]| match mode {
        "missing" => Err(std::io::Error::from_raw_os_error(2)),
        "fails" => Ok(3),
        _ => Ok(0),
    }
}

#[test]
fn share_doc_sync_matches_python_goldens() {
    let cases = fixture("doc_sync_cases.json");
    let cases = cases.as_array().expect("case list");
    assert!(cases.len() >= 50, "every golden case is present");
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = fs::canonicalize(dir.path()).expect("canonical tmp");
        let tmp = root.to_string_lossy().into_owned();
        seed(&root, &case["before"], &tmp);
        let now = || NOW.to_owned();
        let ds = DocSync {
            data_dir: format!("{tmp}/data"),
            root: tmp.clone(),
            now: &now,
            master_sink: None,
        };
        let pandoc = pandoc_stub(case["pandoc"].as_str().expect("pandoc"));
        for (n, step) in case["steps"].as_array().expect("steps").iter().enumerate() {
            if let Some(w) = step.get("write") {
                seed(&root, w, &tmp);
            }
            for rel in step
                .get("remove")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                fs::remove_file(root.join(rel.as_str().expect("rel"))).expect("remove");
            }
            let Some(argv) = step.get("argv").and_then(Value::as_array) else {
                continue;
            };
            let argv: Vec<String> = argv
                .iter()
                .map(|a| a.as_str().expect("arg").replace("<TMP>", &tmp))
                .collect();
            let out = run(&argv, &ds, &pandoc);
            let ctx = format!("{name} step {n}");
            assert_eq!(
                out.stdout.replace(&tmp, "<TMP>"),
                step["stdout"].as_str().expect("stdout"),
                "{ctx}: stdout"
            );
            let want_err = match step["exc"].as_str() {
                Some(exc) => format!("doc_sync: {exc}\n"),
                None => step["stderr"].as_str().expect("stderr").to_owned(),
            };
            assert_eq!(out.stderr.replace(&tmp, "<TMP>"), want_err, "{ctx}: stderr");
            assert_eq!(
                i64::from(out.code),
                step["code"].as_i64().expect("code"),
                "{ctx}: code"
            );
        }
        let want: BTreeMap<String, String> = case["after"]
            .as_object()
            .expect("after")
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().expect("text").to_owned()))
            .collect();
        assert_eq!(snapshot(&root, &tmp), want, "{name}: files after");
    }
}

fn write(p: &Path, text: &str) {
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, text).expect("write");
}

const MASTER: &str = "# Plan\n\nOld paragraph.\n";

/// A published doc in `data/` of `root`, its Doc export edited.
fn published(root: &Path, data: &str, ds_now: &dyn Fn() -> String) {
    write(&root.join("plan.md"), MASTER);
    write(&root.join("exp/base.txt"), "Plan\nOld paragraph.\n");
    write(&root.join("exp/doc.txt"), "Plan\nNew paragraph.\n");
    let ds = DocSync {
        data_dir: data.to_owned(),
        root: root.to_string_lossy().into_owned(),
        now: ds_now,
        master_sink: None,
    };
    ds.register("d1", "plan.md", "gdoc-0001", "user@example.invalid", "Plan")
        .expect("register");
    let base = root.join("exp/base.txt").to_string_lossy().into_owned();
    ds.record_publish("d1", "1", &base, Some("2026-10-21T09:20:31Z"))
        .expect("record");
}

#[test]
fn doc_sync_apply_with_a_sink_leaves_the_master() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonical");
    let now = || NOW.to_owned();
    let data = root.join("data").to_string_lossy().into_owned();
    published(&root, &data, &now);
    let sink = root.join("sink").to_string_lossy().into_owned();
    let ds = DocSync {
        data_dir: data,
        root: root.to_string_lossy().into_owned(),
        now: &now,
        master_sink: Some(sink),
    };
    let export = root.join("exp/doc.txt").to_string_lossy().into_owned();
    let res = ds.pull("d1", &export, None, true).expect("pull");
    assert!(res.dumps().contains(r#""applied": 1"#), "{}", res.dumps());
    assert_eq!(
        fs::read_to_string(root.join("plan.md")).expect("master"),
        MASTER
    );
    assert_eq!(
        fs::read_to_string(root.join("sink/d1.md")).expect("sink copy"),
        "# Plan\n\nNew paragraph.\n"
    );
}

#[test]
fn doc_sync_shadow_seeds_from_the_live_registry_and_writes_nothing_live() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonical");
    let now = || NOW.to_owned();
    let live = root.join("local/doc-sync");
    published(&root, &live.to_string_lossy(), &now);
    let live_before = snapshot(&live, "<none>");
    let master_before = fs::read_to_string(root.join("plan.md")).expect("master");
    let ds = shadow(&root, None, &now).expect("shadow");
    let export = root.join("exp/doc.txt").to_string_lossy().into_owned();
    let status = run(&["status".into(), "d1".into()], &ds, &|_: &[String]| Ok(0));
    assert_eq!(status.code, 0, "{}", status.stderr);
    let pull = run(
        &[
            "pull".into(),
            "d1".into(),
            "--export".into(),
            export,
            "--apply".into(),
        ],
        &ds,
        &|_: &[String]| Ok(0),
    );
    assert_eq!(pull.code, 0, "{}", pull.stderr);
    let prep = run(
        &["prepare-publish".into(), "d1".into(), "--force".into()],
        &ds,
        &|_: &[String]| Ok(0),
    );
    assert_eq!(prep.code, 0, "{}", prep.stderr);
    assert_eq!(
        snapshot(&live, "<none>"),
        live_before,
        "the live dir is only read"
    );
    assert_eq!(
        fs::read_to_string(root.join("plan.md")).expect("master"),
        master_before
    );
    let shadow = shadow_dir(&root);
    assert!(
        shadow.join("registry.json").is_file(),
        "registry seeded into the shadow"
    );
    assert!(
        shadow.join("applied/d1.md").is_file(),
        "--apply lands in the sink"
    );
    assert!(
        prep.stdout
            .contains("local/cache/shadow/doc-sync/out/d1.docx"),
        "{}",
        prep.stdout
    );
}

#[test]
fn doc_sync_binary_writes_only_the_shadow() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonical");
    write(&root.join("ARCHITECT.md"), "# synthetic checkout\n");
    write(&root.join("plan.md"), MASTER);
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-architect-share-requests"))
        .args([
            "doc-sync",
            "register",
            "d1",
            "--master",
            "plan.md",
            "--gdoc",
            "gdoc-0001",
            "--account",
            "user@example.invalid",
            "--title",
            "Plan",
        ])
        .current_dir(&root)
        .env_remove("DOC_SYNC_DIR")
        .output()
        .expect("run binary");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(shadow_dir(&root).join("registry.json").is_file());
    assert!(
        !root.join("local/doc-sync").exists(),
        "nothing written to the live dir"
    );
    let outside = tempfile::tempdir().expect("tempdir");
    let refused = Command::new(env!("CARGO_BIN_EXE_trusty-architect-share-requests"))
        .args(["doc-sync", "status", "d1"])
        .current_dir(outside.path())
        .output()
        .expect("run binary");
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&refused.stderr).starts_with("doc_sync.py: no Architect checkout")
    );
}

/// Every file under `root` outside the shadow data dir.
fn outside_shadow(root: &Path) -> BTreeMap<String, String> {
    let mut all = snapshot(root, "<none>");
    all.retain(|k, _| !k.starts_with("local/cache/shadow/doc-sync/"));
    all
}

const TRAVERSAL: &str = "../../../../../x";

#[test]
fn doc_sync_shadow_register_refuses_a_traversal_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonical");
    let now = || NOW.to_owned();
    write(&root.join("plan.md"), MASTER);
    let ds = shadow(&root, None, &now).expect("shadow");
    for bad in [TRAVERSAL, "", "a/b", "a\\b", "..", "a..b", "a\0b"] {
        let err = ds
            .register(bad, "plan.md", "gdoc-0001", "user@example.invalid", "Plan")
            .expect_err("unsafe id refused");
        let msg = match err {
            DocSyncError::Exit(msg) => msg,
            other => panic!("{bad:?}: not an Exit refusal: {other:?}"),
        };
        assert!(msg.starts_with("doc_sync: refusing doc id "), "{msg}");
    }
    let out = run(
        &[
            "register".into(),
            TRAVERSAL.into(),
            "--master".into(),
            "plan.md".into(),
            "--gdoc".into(),
            "gdoc-0001".into(),
            "--account".into(),
            "user@example.invalid".into(),
            "--title".into(),
            "Plan".into(),
        ],
        &ds,
        &|_: &[String]| Ok(0),
    );
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert_eq!(
        out.stderr,
        "doc_sync: refusing doc id '../../../../../x': in shadow mode an id must be non-empty \
         and hold no '/', '\\', '..' or NUL\n"
    );
    assert!(
        !shadow_dir(&root).join("registry.json").exists(),
        "nothing written"
    );
    // Without a sink the script's behaviour is kept: `register` builds no path from the id.
    let lib = DocSync {
        data_dir: root.join("data").to_string_lossy().into_owned(),
        root: root.to_string_lossy().into_owned(),
        now: &now,
        master_sink: None,
    };
    lib.register(
        "a/b",
        "plan.md",
        "gdoc-0001",
        "user@example.invalid",
        "Plan",
    )
    .expect("library caller keeps the script's behaviour");
}

#[test]
fn doc_sync_shadow_refuses_a_seeded_traversal_id_and_writes_nothing_outside() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonical");
    let now = || NOW.to_owned();
    write(&root.join("plan.md"), MASTER);
    write(&root.join("exp/base.txt"), "Plan\nOld paragraph.\n");
    write(&root.join("exp/doc.txt"), "Plan\nNew paragraph.\n");
    let base = root.join("exp/base.txt").to_string_lossy().into_owned();
    let registry = serde_json::json!({
        TRAVERSAL: {
            "account": "user@example.invalid",
            "gdoc_id": "gdoc-0001",
            "last_publish": {
                "at": "2026-10-21T09:20:31Z",
                "base_snapshot": base,
                "drive_version": "1",
                "master_sha256": "0"
            },
            "master": "plan.md",
            "title": "Plan"
        }
    });
    write(
        &root.join("local/doc-sync/registry.json"),
        &serde_json::to_string_pretty(&registry).expect("json"),
    );
    let ds = shadow(&root, None, &now).expect("shadow");
    let before = outside_shadow(&root);
    let export = root.join("exp/doc.txt").to_string_lossy().into_owned();
    let argvs: [&[&str]; 4] = [
        &["pull", TRAVERSAL, "--export", &export, "--apply"],
        &["status", TRAVERSAL],
        &["prepare-publish", TRAVERSAL, "--force"],
        &[
            "record-publish",
            TRAVERSAL,
            "--drive-version",
            "2",
            "--export",
            &export,
        ],
    ];
    for argv in argvs {
        let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
        let out = run(&argv, &ds, &|_: &[String]| Ok(0));
        assert_eq!(out.code, 1, "{argv:?}: {}", out.stdout);
        assert!(
            out.stderr.starts_with("doc_sync: refusing doc id "),
            "{argv:?}: {}",
            out.stderr
        );
    }
    assert_eq!(
        outside_shadow(&root),
        before,
        "nothing written outside the shadow"
    );
    let shadow = shadow_dir(&root);
    assert!(!shadow.join("pulls").exists(), "no pull files built");
    assert!(!shadow.join("applied").exists(), "no merged master written");
}
