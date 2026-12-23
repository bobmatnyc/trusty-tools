//! #12277: the rig table (`local/rig.json`) loads typed values and refuses bad ones.
//!
//! Every value here is synthetic.

use trusty_architect::architect_config::{RIG_ENV, Rig, load_rig};

fn root_with(config: Option<&str>) -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(root.path().join("local")).expect("local");
    if let Some(text) = config {
        std::fs::write(root.path().join("local/rig.json"), text).expect("write");
    }
    root
}

fn no_env(_: &str) -> Option<String> {
    None
}

#[test]
fn rig_missing_file_is_empty_defaults() {
    for config in [None, Some(""), Some("  \n")] {
        let root = root_with(config);
        let rig = load_rig(root.path(), &no_env).expect("defaults");
        assert_eq!(
            rig,
            Rig {
                path: root
                    .path()
                    .join("local/rig.json")
                    .to_string_lossy()
                    .into_owned(),
                ..Rig::default()
            }
        );
    }
    let root = root_with(None);
    let missing = root
        .path()
        .join("nowhere.json")
        .to_string_lossy()
        .into_owned();
    let env = move |k: &str| (k == RIG_ENV).then(|| missing.clone());
    let e = load_rig(root.path(), &env).expect_err("a named file must exist");
    assert!(
        e.0.ends_with("named by ARCHITECT_RIG_CONFIG, but does not exist"),
        "{e}"
    );
}

#[test]
fn rig_reads_every_key() {
    let root = root_with(Some(
        r#"{
        "watched_repos": ["org-a/one", "org-b/two"],
        "priority_repos": ["org-a/one"],
        "gh_config_dirs": {"Org-A": "~/.config/gh-x", "handle-a": "~/.config/gh-x"},
        "gh_config_dir_default": "~/.config/gh-example",
        "production_sessions": ["tm-prod-01"],
        "factory_sessions": ["tm-factory-01", "tm-factory-02"],
        "factory_sender_aliases": {"tm-factory-01": ["tm-old-01", "tm-old-02"]},
        "work_driver_skip": ["tm-edge-*"],
        "parked_projects": ["org-b/parked"],
        "default_orgs": {"two": "org-b"},
        "own_projects": ["architect", "org-a/architect"],
        "org_palace": "palace-x",
        "owner_handles": ["owner-x"],
        "runner_name": "RUNNER",
        "runner_jobs_log": "~/logs/runner/jobs.log"
    }"#,
    ));
    let rig = load_rig(root.path(), &no_env).expect("loads");
    assert_eq!(rig.watched_repos, ["org-a/one", "org-b/two"]);
    assert_eq!(rig.priority_repos, ["org-a/one"]);
    assert_eq!(
        rig.gh_config_dirs.keys().collect::<Vec<_>>(),
        ["handle-a", "org-a"]
    );
    assert_eq!(rig.gh_config_dir_default, "~/.config/gh-example");
    assert_eq!(rig.production_sessions, ["tm-prod-01"]);
    assert_eq!(rig.factory_sessions, ["tm-factory-01", "tm-factory-02"]);
    assert_eq!(
        rig.factory_sender_aliases.into_iter().collect::<Vec<_>>(),
        [(
            "tm-factory-01".to_owned(),
            vec!["tm-old-01".to_owned(), "tm-old-02".to_owned()]
        )]
    );
    assert_eq!(rig.work_driver_skip, ["tm-edge-*"]);
    assert_eq!(rig.parked_projects, ["org-b/parked"]);
    assert_eq!(
        rig.default_orgs.get("two").map(String::as_str),
        Some("org-b")
    );
    assert_eq!(rig.own_projects, ["architect", "org-a/architect"]);
    assert_eq!(rig.org_palace, "palace-x");
    assert_eq!(rig.owner_handles, ["owner-x"]);
    assert_eq!(rig.runner_name, "RUNNER");
    assert_eq!(rig.runner_jobs_log, "~/logs/runner/jobs.log");
}

#[test]
fn rig_refuses_bad_type_without_the_value() {
    for (text, want) in [
        (
            r#"{"watched_repos": "org-a/secret-value"}"#,
            "watched_repos: must be a list of strings",
        ),
        (
            r#"{"factory_sessions": ["ok", 7]}"#,
            "factory_sessions: must be a list of strings",
        ),
        (
            r#"{"default_orgs": {"two": ["secret-value"]}}"#,
            "default_orgs.two: must be a string",
        ),
        (
            r#"{"gh_config_dirs": "secret-value"}"#,
            "gh_config_dirs: must be an object of name -> string",
        ),
        (
            r#"{"factory_sender_aliases": {"tm-a": "secret-value"}}"#,
            "factory_sender_aliases.tm-a: must be a list of strings",
        ),
        (
            r#"{"factory_sender_aliases": ["secret-value"]}"#,
            "factory_sender_aliases: must be an object of name -> list of strings",
        ),
        (r#"{"org_palace": 3}"#, "org_palace: must be a string"),
        (r#"{"watched_repo": []}"#, "watched_repo: is not a rig key"),
        ("[]", "the top level must be a JSON object"),
        ("{", "not valid JSON"),
    ] {
        let root = root_with(Some(text));
        let e = load_rig(root.path(), &no_env).expect_err(text);
        assert!(e.0.contains(want), "{text}: {e}");
        assert!(
            !e.0.contains("secret-value"),
            "{text}: the value leaked: {e}"
        );
    }
}

#[test]
fn rig_gh_config_dir_for_folds_case() {
    let root = root_with(Some(
        r#"{"gh_config_dirs": {"Org-A": "~/.config/gh-x"}, "gh_config_dir_default": "/abs/gh-example"}"#,
    ));
    let rig = load_rig(root.path(), &no_env).expect("loads");
    let home = Some("/h/u");
    assert_eq!(
        rig.gh_config_dir_for("ORG-a", home).as_deref(),
        Some("/h/u/.config/gh-x")
    );
    assert_eq!(
        rig.gh_config_dir_for("other", home).as_deref(),
        Some("/abs/gh-example")
    );
    assert_eq!(Rig::default().gh_config_dir_for("org-a", home), None);
}

#[test]
fn rig_reads_boards() {
    // #12299: board_feed.py's BOARDS table, read from the rig.
    let root = root_with(Some(
        r#"{"boards": [
        {"key": "owner-a/45", "owner": "owner-a", "kind": "user", "number": 45, "gh_config": "gh-a",
         "min_interval_s": 3600, "url": "https://host.example.com/u/45", "sessions": ["pm-a", "pm-b"]},
        {"key": "org-b/2", "owner": "org-b", "number": 2, "gh_config": "gh-b",
         "url": "https://host.example.com/o/2", "sessions": []}
    ]}"#,
    ));
    let rig = load_rig(root.path(), &no_env).expect("loads");
    assert_eq!(rig.boards.len(), 2);
    assert_eq!(rig.boards[0].kind, "user");
    assert_eq!(rig.boards[0].min_interval_s, 3600);
    assert_eq!(rig.boards[0].sessions, ["pm-a", "pm-b"]);
    assert_eq!(
        rig.boards[1].kind, "organization",
        "the script's default kind"
    );
    assert_eq!(rig.boards[1].min_interval_s, 0);
    assert_eq!(rig.boards[1].number, 2);
}

#[test]
fn rig_refuses_a_bad_board() {
    let ok =
        r#""key": "k", "owner": "o", "number": 1, "gh_config": "g", "url": "u", "sessions": []"#;
    for (text, want) in [
        (
            r#"{"boards": {"k": 1}}"#.to_owned(),
            "boards: must be a list of objects",
        ),
        (
            r#"{"boards": ["secret-value"]}"#.to_owned(),
            "boards[0]: must be an object",
        ),
        (
            format!(r#"{{"boards": [{{{ok}, "number": "secret-value"}}]}}"#),
            "boards[0].number: must be an integer",
        ),
        (
            format!(r#"{{"boards": [{{{ok}, "sessions": [7]}}]}}"#),
            "boards[0].sessions: must be a list of strings",
        ),
        (
            format!(r#"{{"boards": [{{{ok}, "colour": "x"}}]}}"#),
            "boards[0].colour: is not a board key",
        ),
        (
            r#"{"boards": [{"key": "k"}]}"#.to_owned(),
            "boards[0].owner: is required",
        ),
    ] {
        let root = root_with(Some(&text));
        let e = load_rig(root.path(), &no_env).expect_err("refused");
        assert!(e.0.ends_with(want), "{text}: {e}");
        assert!(!e.0.contains("secret-value"), "the value never shows: {e}");
    }
}
