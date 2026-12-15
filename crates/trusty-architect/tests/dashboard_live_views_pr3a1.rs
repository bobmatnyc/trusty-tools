//! The views PR3a-1 serves (#12717): CLI Profiles, key names, the page's
//! feature flags and the page under a mount prefix.
//!
//! Why: these routes answered 404 from `LiveViews`; each must match the
//! frozen Python (the profiles golden) or hold a safety property (names only,
//! stdin closed), and the page must work behind the console prefix.
//! What: the CLI Profiles view runs the profiles golden's first snapshot step
//! through `LiveViews`; the key-names view runs a real stub child;
//! the handler tests drive `Dashboard::handle` over the serve fixture tree.

mod exec_stub;
mod live_views_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use live_views_support::{NOW, live, options, serve_tree, sources};
use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::dashboard::serve::live_views::{CliSources, EnvFn, KeyNames, key_runner};
use trusty_architect::dashboard::serve::{DashRequest, Dashboard, Prefix, Views};
use trusty_architect::profiles::{RunReply, Runner};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for e in std::fs::read_dir(from).expect("read_dir") {
        let e = e.expect("entry");
        let dest = to.join(e.file_name());
        if e.file_type().expect("type").is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).expect("copy");
        }
    }
}

/// git and the auth checks, answered from `fakes.json` (as `profiles_parity.rs`).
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
                code: r[0].as_i64().expect("code") as i32,
                stdout: r[1].as_str().expect("stdout").to_owned(),
                stderr: r[2].as_str().expect("stderr").to_owned(),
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
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default();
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
            let last = Path::new(dir)
                .file_name()
                .map_or(String::new(), |f| f.to_string_lossy().into_owned());
            key = format!("{key}|{last}");
        }
        reply(self.table["checks"].get(&key).unwrap_or(&Value::Null))
    }
}

/// `LiveViews::cli_profiles` answers the frozen Python's first snapshot bytes.
#[test]
fn live_cli_profiles_view_matches_the_python_snapshot_golden() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(tmp.path())
        .expect("canonical")
        .to_string_lossy()
        .into_owned();
    copy_tree(&fixtures().join("tree"), &Path::new(&root).join("tree"));
    let work = Path::new(&root).join("snap");
    std::fs::create_dir_all(&work).expect("work");
    let file = work.join("cli-profiles.json");
    std::fs::copy(fixtures().join("cli-profiles.json"), &file).expect("table");
    let table = std::fs::read_to_string(fixtures().join("fakes.json")).expect("fakes");
    let fakes = Fakes {
        table: serde_json::from_str(&table).expect("fakes JSON"),
        checks: AtomicUsize::new(0),
    };
    let golden: Value = serde_json::from_str(
        &std::fs::read_to_string(fixtures().join("golden.json")).expect("golden"),
    )
    .expect("golden JSON");
    let step = &golden["snapshot"][0];
    let home = format!("{root}/tree/hd");
    let (dir, scratch) = live_views_support::padded_root();
    let mut src = sources(Path::new(&scratch));
    src.cli = CliSources {
        file,
        roots: vec![PathBuf::from(format!("{root}/tree/projects"))],
        home: Some(home.clone()),
        env: vec![
            ("HOME".into(), home),
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("GH_TOKEN".into(), "t0".into()),
            ("KEEP".into(), "1".into()),
        ],
        runner: Arc::new(fakes),
        ttl: 60,
    };
    // The golden's `now` is its first step's clock.
    src.clock = Arc::new(FakeClock::new(step["now"].as_f64().expect("now")));
    let tree = serve_tree(dir.path());
    let views = live(
        &options(&tree, Vec::new(), PathBuf::from(&scratch).join("inbox")),
        src,
    );
    let body = views
        .cli_profiles(false)
        .expect("no OS error")
        .expect("a snapshot")
        .replace(&root, "ROOT");
    assert_eq!(body, step["body"].as_str().expect("golden body"));
}

fn key_stub(dir: &Path) -> String {
    let path = dir.join("tm-stub");
    let script = "#!/bin/sh\n\
        [ \"$1 $2\" = \"secrets list\" ] || exit 9\n\
        if read -r _line; then echo \"STDIN-OPEN\"; fi\n\
        echo \"proj-a (Project):\"\n\
        echo \"  API_KEY\"\n\
        echo \"  sk-live-0123456789 trailing words\"\n\
        echo \"  PASSWORD=hunter2\"\n\
        echo \"hunter2\"\n\
        echo \"owner-a (Owner):\"\n\
        echo \"  ORG_KEY (push-only for agents)\"\n";
    exec_stub::write_executable(&path, script).expect("stub");
    path.to_string_lossy().into_owned()
}

/// The real runner runs `$TM_BIN secrets list` with stdin closed, and no value
/// line of the child's output reaches the answer.
#[test]
fn live_key_names_child_has_closed_stdin_and_no_value_is_emitted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let stub = key_stub(tmp.path());
    let env: EnvFn = Arc::new(move |k: &str| (k == "TM_BIN").then(|| stub.clone()));
    let view = KeyNames::new(key_runner(env), Arc::new(FakeClock::new(NOW)));
    let projects = json!({"projects": [{
        "id": "p1", "label": "acme/app", "owner": "acme", "no_github_url": false,
        "scanned": true, "root": tmp.path().to_string_lossy(),
    }], "registry_error": null})
    .to_string();
    let body = view.get(&|| Ok(projects.clone()), false).expect("answer");
    for leak in [
        "STDIN-OPEN",
        "sk-live",
        "hunter2",
        "PASSWORD",
        "trailing words",
    ] {
        assert!(!body.contains(leak), "{leak} leaked: {body}");
    }
    let j: Value = serde_json::from_str(&body).expect("JSON");
    let owner = &j["owners"][0];
    assert_eq!(
        owner["projects"][0]["names"],
        json!([{"name": "API_KEY", "push_only": false}])
    );
    assert_eq!(owner["vaults"][0]["names"][0]["name"], "ORG_KEY");
    assert_eq!(owner["vaults"][0]["names"][0]["push_only"], true);

    let env: EnvFn = Arc::new(|k: &str| (k == "TM_BIN").then(|| "/no/such/tm".to_owned()));
    let view = KeyNames::new(key_runner(env), Arc::new(FakeClock::new(NOW)));
    let body = view.get(&|| Ok(projects.clone()), false).expect("answer");
    assert!(body.contains("tm could not be run"), "{body}");
}

fn dashboard(prefix: Option<Prefix>) -> (tempfile::TempDir, Dashboard) {
    let (dir, scratch) = live_views_support::padded_root();
    let tree = serve_tree(dir.path());
    let src = sources(Path::new(&scratch));
    let projects = vec![("architect".to_owned(), tree.clone())];
    let opts = options(&tree, projects, PathBuf::from(&scratch).join("inbox"));
    let views: Arc<dyn Views> = Arc::new(live(&opts, src));
    let dash = Dashboard::new(opts, views).expect("handler builds");
    let dash = match prefix {
        Some(p) => dash.with_prefix(p),
        None => dash,
    };
    (dir, dash)
}

fn get(dash: &Dashboard, target: &str) -> (u16, String) {
    let resp = dash.handle(
        DashRequest {
            method: "GET".into(),
            target: target.into(),
            headers: vec![("Host".into(), "127.0.0.1:7890".into())],
        },
        Vec::new(),
    );
    (
        resp.status,
        String::from_utf8_lossy(&resp.body).into_owned(),
    )
}

/// `/config.json` carries exactly what `LiveViews` serves: Secrets is off
/// (its routes 404), CLI Profiles and (#12717 PR3b) the project lifecycle are on.
#[test]
fn live_config_json_reports_the_served_features() {
    let (_dir, dash) = dashboard(None);
    let (status, body) = get(&dash, "/config.json");
    assert_eq!(status, 200, "{body}");
    let j: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(
        j["features"],
        json!({"secrets": false, "cli_profiles": true, "project_lifecycle": true}),
        "{body}"
    );
}

/// The two routes answer 200 / the route 500 instead of the old 404.
#[test]
fn live_key_names_and_cli_profiles_are_routed() {
    let (_dir, dash) = dashboard(None);
    let (status, body) = get(&dash, "/api/projects/key-names");
    assert_eq!(status, 200, "{body}");
    let j: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(j["owners"], json!([]), "{body}");
    assert_eq!(j["registry_error"], Value::Null, "{body}");
    let (status, body) = get(&dash, "/api/cli-profiles");
    assert_eq!(status, 500, "{body}");
    assert!(body.contains("cli_profiles_unreadable"), "{body}");
}

/// Doc sync stays read-only (ruling Q4): `refresh=1` gets the same
/// `{"share": false}` and starts nothing.
#[test]
fn live_doc_sync_refresh_is_read_only() {
    let (_dir, dash) = dashboard(None);
    for target in [
        "/doc-sync/architect/notes/plan.md",
        "/doc-sync/architect/notes/plan.md?refresh=1",
    ] {
        let (status, body) = get(&dash, target);
        assert_eq!(
            (status, body.as_str()),
            (200, "{\"share\": false}"),
            "{target}"
        );
    }
}

/// Under a prefix the page links, shim and script literals resolve below the
/// mount; without one the served page is the unchanged fixture.
#[test]
fn live_page_is_adapted_only_under_a_prefix() {
    let (_dir, plain) = dashboard(None);
    let (status, page) = get(&plain, "/");
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("href=\"/static/tokens.css"), "{page}");
    assert!(!page.contains("prefix shim"), "{page}");

    let prefix = Prefix::new("/tools/architect", "/api/architect").expect("prefix");
    let (_dir2, mounted) = dashboard(Some(prefix));
    let (status, page) = get(&mounted, "/");
    assert_eq!(status, 200, "{page}");
    assert!(
        page.contains("href=\"/tools/architect/static/tokens.css"),
        "{page}"
    );
    assert!(page.contains("API = \"/api/architect\""), "{page}");
    let (status, live) = get(&mounted, "/live");
    assert_eq!(status, 200, "{live}");
    assert!(live.contains("prefix shim"), "{live}");
}
