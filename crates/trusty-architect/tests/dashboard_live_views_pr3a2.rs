//! The read views PR3a-2 serves (#12717): the Build view, the cancel
//! lookup, `/briefs` and `/media`.
//!
//! Why: these four `LiveViews` calls answered 404; each must answer what
//! the frozen Python answers for the same input, and every read failure
//! must be the route's 500, never an empty success.
//! What: `tests/fixtures/pr3a2/golden.json` holds a synthetic tree, a store
//! and the frozen Python's answer per view. `gen.py` beside it recorded
//! them: `dashboard_build.build` with its log paths pointed into the tree
//! (the gate host written `GATE`, the owner `Owner`), the cancel route's
//! `build(now, 7)["items"]`, and `Handler._brief_rows` / `Handler._media`
//! over a dir store of the tree. Each test materializes the tree under a
//! fresh root (`$ROOT`) and compares the Rust view to the golden. The
//! failure tests break one input the script read as "no lines" or raised on.

mod live_views_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use live_views_support::{
    build_sources, expand, live, materialize, options, padded_root, sources, write_store,
};
use trusty_architect::FakeClock;
use trusty_architect::dashboard::serve::live_views::LiveViews;
use trusty_architect::dashboard::serve::{ViewError, Views};
use trusty_architect::il::Json;

fn golden() -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pr3a2/golden.json");
    Json::parse(&std::fs::read_to_string(p).expect("golden readable")).expect("golden is JSON")
}

fn case<'a>(g: &'a Json, name: &str) -> &'a Json {
    g.arr("cases")
        .iter()
        .find(|c| c.s("name") == name)
        .expect("the case is in the golden")
}

/// The golden's tree under a fresh root, and `LiveViews` over it.
///
/// `edit` changes the materialized tree before the views open.
fn setup(g: &Json, edit: &dyn Fn(&Path)) -> (tempfile::TempDir, String, LiveViews) {
    let (dir, root) = padded_root();
    materialize(&root, g.get("files").expect("files"));
    let r = PathBuf::from(&root);
    write_store(&r.join("tree/store"), g.get("store").expect("store"));
    edit(&r);
    let projects: Vec<(String, PathBuf)> = g
        .get("projects")
        .map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                PathBuf::from(expand(v.as_str().unwrap_or_default(), &root)),
            )
        })
        .collect();
    let opts = options(&r.join("tree"), projects, r.join("inbox"));
    let mut src = sources(&r);
    src.architect_il = r.join("arch-il");
    src.clock = Arc::new(FakeClock::new(live_views_support::num(g.get("now"))));
    let env: Vec<(String, String)> = g
        .get("env")
        .map(Json::entries)
        .unwrap_or_default()
        .iter()
        .map(|(k, v)| (k.clone(), expand(v.as_str().unwrap_or_default(), &root)))
        .collect();
    src.env = Arc::new(move |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()));
    src.build = build_sources();
    src.build.jobs_log = Some(r.join("jobs.log"));
    let views = live(&opts, src);
    (dir, root, views)
}

fn expected(c: &Json, root: &str) -> String {
    expand(c.s("expected"), root)
}

/// A 500 whose message names `what`.
fn assert_500(got: Result<String, ViewError>, what: &str) {
    match got {
        Err(ViewError::Failed(m)) => assert!(m.contains(what), "{m}"),
        other => panic!("expected a 500 naming {what}, got {other:?}"),
    }
}

#[test]
fn build_view_matches_the_python_golden() {
    let g = golden();
    for name in ["build", "build_days_clamped"] {
        let c = case(&g, name);
        let (_d, root, views) = setup(&g, &|_| {});
        let days = c.i("days").expect("days");
        assert_eq!(
            views.build(days).expect("build answers"),
            expected(c, &root),
            "{name}"
        );
    }
}

#[test]
fn build_items_match_the_python_golden() {
    let g = golden();
    let (_d, root, views) = setup(&g, &|_| {});
    let got = views.build_items().expect("the lookup answers");
    assert_eq!(got, expected(case(&g, "build_items"), &root));
}

#[test]
fn brief_rows_match_the_python_golden() {
    let g = golden();
    let (_d, root, views) = setup(&g, &|_| {});
    let got = views.brief_rows().expect("brief rows");
    assert_eq!(got, expected(case(&g, "brief_rows"), &root));
}

#[test]
fn media_rows_match_the_python_golden() {
    let g = golden();
    let c = case(&g, "media_rows");
    let (_d, root, views) = setup(&g, &|_| {});
    let want: Vec<String> = c
        .arr("want")
        .iter()
        .filter_map(|w| w.as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        views.media_rows(&want).expect("media rows"),
        expected(c, &root)
    );
}

#[test]
fn build_view_unreadable_log_is_a_500() {
    // The script read an unreadable alerts log as no lines (#12717 fail closed).
    let g = golden();
    let (_d, _root, views) = setup(&g, &|r| {
        std::fs::remove_file(r.join("inbox/alerts.jsonl")).expect("rm");
        std::fs::create_dir(r.join("inbox/alerts.jsonl")).expect("a directory in its place");
    });
    assert_500(views.build(1), "alerts.jsonl");
    assert_500(views.build_items(), "alerts.jsonl");
}

#[test]
fn build_view_unreadable_il_log_is_a_500() {
    let g = golden();
    let (_d, _root, views) = setup(&g, &|r| {
        let log = r.join("il/.trusty-mpm/datg/log.jsonl");
        std::fs::remove_file(&log).expect("rm");
        std::fs::create_dir(&log).expect("a directory in its place");
    });
    assert_500(views.build(1), "log.jsonl");
}

#[test]
fn build_view_skips_an_act_without_ts() {
    // #12717 ruling: a malformed IL record is skipped, so the view still
    // answers, and answers what it answers without that record.
    let g = golden();
    let (_d, root, views) = setup(&g, &|r| {
        let log = r.join("il/.trusty-mpm/datg/log.jsonl");
        let mut text = std::fs::read_to_string(&log).expect("log");
        text.push_str("{\"t\": \"2026-11-20T10:50Z\", \"kind\": \"act\", \"who\": \"arch\", \"what\": \"no ts\"}\n");
        std::fs::write(&log, text).expect("log");
    });
    assert_eq!(
        views.build(1).expect("a record without ts is skipped"),
        expected(case(&g, "build"), &root)
    );
}

#[test]
fn brief_rows_unlistable_folder_is_a_500() {
    // A brief folder that cannot be listed (a symlink loop): `os.walk` skipped it.
    // The golden gives alpha no brief folder, so the loop takes its place.
    let g = golden();
    let (_d, _root, views) = setup(&g, &|r| {
        let briefs = r.join("alpha/docs/briefs");
        std::os::unix::fs::symlink(&briefs, &briefs).expect("loop");
    });
    assert_500(views.brief_rows(), "briefs");
    assert_500(views.media_rows(&["image".to_owned()]), "briefs");
}

#[test]
fn brief_rows_unreadable_brief_is_a_500() {
    // The script raised on a brief it could not read (a 500), as here.
    use std::os::unix::fs::PermissionsExt;
    let g = golden();
    let (_d, root, views) = setup(&g, &|r| {
        let p = r.join("arch/local/briefs/notes.md");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    });
    let p = PathBuf::from(&root).join("arch/local/briefs/notes.md");
    if std::fs::read(&p).is_ok() {
        eprintln!("skipped: this user reads a mode-000 file (root)");
        return;
    }
    assert_500(views.brief_rows(), "notes.md");
}

#[test]
fn brief_rows_skip_malformed_registry_lines() {
    // #12717 ruling: a malformed registry line is skipped, where the script
    // raised. Each line below raised before: not JSON, a non-string `path`,
    // a non-string `created` (on a brief only the registry lists), a
    // `replaces` that is not iterable, an `id` the marking cannot number
    // ("brief-001", "hello") on a real file, and a non-string `id` in the
    // media id sync's registry. The rows must equal the golden, which has
    // none of them.
    let g = golden();
    let (_d, root, views) = setup(&g, &|r| {
        std::fs::write(r.join("alpha/deliver/extra.md"), "# Extra\n").expect("extra");
        let reg = r.join("tree/local/briefs/registry.jsonl");
        let mut text = std::fs::read_to_string(&reg).expect("registry");
        text.push_str(concat!(
            "{not json\n",
            "{\"id\": \"MB0a07\", \"project\": \"alpha\", \"path\": 5}\n",
            "{\"id\": \"MB0a08\", \"project\": \"alpha\", \"path\": \"deliver/extra.md\", ",
            "\"created\": [\"x\"]}\n",
            "{\"id\": \"MB0a09\", \"project\": \"alpha\", \"path\": \"deliver/extra.md\", ",
            "\"replaces\": 7}\n",
            "{\"id\": \"brief-001\", \"project\": \"alpha\", \"path\": \"deliver/extra.md\"}\n",
            "{\"id\": \"hello\", \"project\": \"alpha\", \"path\": \"deliver/extra.md\"}\n",
        ));
        std::fs::write(&reg, text).expect("registry");
        std::fs::create_dir_all(r.join("tree/briefs")).expect("sync registry dir");
        std::fs::write(
            r.join("tree/briefs/registry.jsonl"),
            "{not json\n{\"id\": 5}\n",
        )
        .expect("sync registry");
    });
    assert_eq!(
        views.brief_rows().expect("malformed lines are skipped"),
        expected(case(&g, "brief_rows"), &root)
    );
    let c = case(&g, "media_rows");
    let want: Vec<String> = c
        .arr("want")
        .iter()
        .filter_map(|w| w.as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        views
            .media_rows(&want)
            .expect("malformed lines are skipped"),
        expected(c, &root)
    );
}

#[test]
fn brief_rows_list_a_brief_whose_id_marker_is_malformed() {
    // #12717 ruling 15:39Z: a brief with a malformed id must not 500 the view.
    // A frontmatter `brief_id` and a marker outside the id grammar never become
    // the row's `brief_id` (as in the script), so the file lists without an id
    // next to a good brief.
    let g = golden();
    let (_d, _root, views) = setup(&g, &|r| {
        let dir = r.join("arch/local/briefs");
        std::fs::write(
            dir.join("odd-id.md"),
            "---\nbrief_id: brief-001\n---\n<!-- brief-id: brief-001 -->\n# Odd brief\n",
        )
        .expect("odd");
        std::fs::write(dir.join("good-id.md"), "# MB0a0b: Good brief\n").expect("good");
    });
    let rows = Json::parse(&views.brief_rows().expect("the view answers")).expect("json");
    let find = |path: &str| {
        rows.as_arr()
            .expect("a list")
            .iter()
            .find(|r| r.s("path") == path)
            .unwrap_or_else(|| panic!("{path} is listed"))
            .clone()
    };
    assert_eq!(find("local/briefs/good-id.md").s("brief_id"), "MB0a0b");
    assert!(
        find("local/briefs/odd-id.md")
            .get("brief_id")
            .is_some_and(|b| !b.truthy())
    );
}

#[test]
fn brief_rows_unreadable_registry_is_a_500() {
    // An I/O failure on the registry stays a 500 (#12717 ruling).
    use std::os::unix::fs::PermissionsExt;
    let g = golden();
    let (_d, root, views) = setup(&g, &|r| {
        let p = r.join("tree/local/briefs/registry.jsonl");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    });
    let p = PathBuf::from(&root).join("tree/local/briefs/registry.jsonl");
    if std::fs::read(&p).is_ok() {
        eprintln!("skipped: this user reads a mode-000 file (root)");
        return;
    }
    assert_500(views.brief_rows(), "registry.jsonl");
}
