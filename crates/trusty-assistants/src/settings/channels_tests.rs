//! `ta settings channels` (#14066) over temp homes and a temp agents dir.
//!
//! What: every case writes its own fixture files; nothing sends a message,
//! reads a credential or creates a grant.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;
use crate::settings::cli::parse_flags;

/// A temp tree: assistant homes `ids` under `assistants/`, an agent file
/// `agents/<id>.toml` for each of `agents`, and the harness-wide channels.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    dirs: Vec<PathBuf>,
    globals: Vec<Channel>,
}

impl Fixture {
    fn new(ids: &[&str], agents: &[&str]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("assistants");
        let agents_dir = dir.path().join("agents");
        std::fs::create_dir_all(&agents_dir).expect("mkdir agents");
        for id in ids {
            std::fs::create_dir_all(root.join(id)).expect("mkdir home");
        }
        for name in agents {
            let body = format!("[agent]\nname = '{name}'\n");
            std::fs::write(agents_dir.join(format!("{name}.toml")), body).expect("write agent");
        }
        Self {
            _dir: dir,
            root,
            dirs: vec![agents_dir],
            globals: Vec::new(),
        }
    }

    fn channels_file(&self, name: &str) -> PathBuf {
        self.dirs[0].join(format!("{name}.channels.json"))
    }

    async fn run(
        &self,
        verb: &str,
        words: &[&str],
        input: Option<&str>,
    ) -> Result<Value, SettingsError> {
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        let mut flags = parse_flags(&words).expect("flags");
        run_at(
            &self.root,
            &self.dirs,
            &self.globals,
            verb,
            &mut flags,
            input,
        )
        .await
    }

    async fn get(&self, id: &str) -> Result<Value, SettingsError> {
        self.run("get", &["--assistant", id], None).await
    }

    async fn set(&self, id: &str, revision: &str, bindings: &str) -> Result<Value, SettingsError> {
        self.run(
            "set",
            &["--assistant", id, "--revision", revision],
            Some(bindings),
        )
        .await
    }
}

/// One Slack binding, as a client sends it.
fn team() -> Value {
    json!({"id": "team", "name": "Team", "provider": "slack", "target": "C123456",
           "enabled": true, "send_enabled": true})
}

/// A harness-wide `[[channels]]` entry, all switches on.
fn global(id: &str, name: &str, target: &str) -> Channel {
    Channel {
        id: id.into(),
        name: name.into(),
        provider: "slack".into(),
        target: target.into(),
        enabled: true,
        send_enabled: true,
        ..Channel::default()
    }
}

fn assert_absent(path: &Path) {
    assert!(!path.exists(), "nothing written: {}", path.display());
}

#[tokio::test]
async fn channels_get_reads_the_saved_bindings() {
    let fx = Fixture::new(&["izzie"], &["izzie"]);
    let stored = json!([team()]).to_string();
    std::fs::write(fx.channels_file("izzie"), &stored).expect("seed");
    let view = fx.get("izzie").await.expect("view");
    assert_eq!(view["instance"], "izzie");
    assert_eq!(view["revision"], json!(revision_of(&stored)));
    assert_eq!(
        view["entries"],
        json!([{"id": "team", "title": "Team", "detail": "Slack C123456", "bound": true,
                "enabled": true, "send_enabled": true, "receive_enabled": false}])
    );
    assert_eq!(view["bindings"][0]["target"], "C123456");
    assert_eq!(view["inert_overlays"], json!([]));
}

/// #14066 critic HIGH: every harness channel is a row, one per id; an
/// unbound one is `bound: false` with every switch off; `bindings` stays the
/// stored list.
#[tokio::test]
async fn channels_get_lists_every_harness_channel() {
    let mut fx = Fixture::new(&["izzie"], &["izzie"]);
    fx.globals = vec![
        global("ops", "Ops", "C999999"),
        global("news", "News", "C888888"),
    ];
    let overlay = json!({"id": "ops", "name": "Ops here", "provider": "slack", "target": "",
                         "enabled": true});
    std::fs::write(
        fx.channels_file("izzie"),
        json!([team(), overlay]).to_string(),
    )
    .expect("seed");
    let view = fx.get("izzie").await.expect("view");
    assert_eq!(
        view["entries"],
        json!([
            {"id": "team", "title": "Team", "detail": "Slack C123456", "bound": true,
             "enabled": true, "send_enabled": true, "receive_enabled": false},
            {"id": "ops", "title": "Ops here", "detail": "Slack C999999", "bound": true,
             "enabled": true, "send_enabled": false, "receive_enabled": false},
            {"id": "news", "title": "News", "detail": "Slack C888888", "bound": false,
             "enabled": false, "send_enabled": false, "receive_enabled": false},
        ])
    );
    let stored: Vec<&str> = view["bindings"]
        .as_array()
        .expect("bindings")
        .iter()
        .filter_map(|b| b["id"].as_str())
        .collect();
    assert_eq!(stored, ["team", "ops"], "no global is added to `bindings`");
}

#[tokio::test]
async fn channels_set_then_get_returns_the_saved_value() {
    let fx = Fixture::new(&["izzie"], &["izzie"]);
    let empty = fx.get("izzie").await.expect("empty view");
    assert_eq!(empty["entries"], json!([]));
    let revision = empty["revision"].as_str().expect("revision").to_owned();
    let bindings = json!([team()]).to_string();
    let saved = fx.set("izzie", &revision, &bindings).await.expect("saved");
    assert_ne!(
        saved["revision"],
        json!(revision),
        "a save moves the revision"
    );
    let reread = fx.get("izzie").await.expect("reread");
    assert_eq!(reread, saved, "a later get returns what the save answered");
    assert_eq!(reread["entries"][0]["id"], "team");
    assert!(fx.channels_file("izzie").is_file(), "persisted");

    // The old revision is now stale, and the stale save writes nothing.
    let before = std::fs::read_to_string(fx.channels_file("izzie")).expect("read");
    let err = fx.set("izzie", &revision, "[]").await.expect_err("stale");
    assert_eq!(err.kind(), Some("stale_revision"), "{err}");
    let after = std::fs::read_to_string(fx.channels_file("izzie")).expect("read");
    assert_eq!(before, after);
}

/// #14066 critic MEDIUM: the save's answer is the view of the bytes it wrote,
/// built in `set_at` under the write's lock, not a later re-read.
#[tokio::test]
async fn a_committed_save_answers_from_what_it_wrote() {
    let fx = Fixture::new(&["izzie"], &["izzie"]);
    let id = AssistantInstanceId::new("izzie").expect("id");
    let bindings = json!([team()]).to_string();
    let answer = set_at(&fx.dirs, &id, &[], &revision_of("[]"), &bindings)
        .await
        .expect("committed");
    let written = std::fs::read_to_string(fx.channels_file("izzie")).expect("read");
    assert_eq!(answer["revision"], json!(revision_of(&written)));
    assert_eq!(answer["instance"], "izzie");
    assert_eq!(answer["bindings"][0]["id"], "team");
    assert_eq!(answer["entries"][0]["bound"], true);
}

#[tokio::test]
async fn a_malformed_channels_body_is_invalid_and_writes_nothing() {
    let fx = Fixture::new(&["izzie"], &["izzie"]);
    let revision = revision_of("[]");
    let mut extra = team();
    extra["secret"] = json!("x");
    let mut bad_target = team();
    bad_target["target"] = json!("https://host");
    let duplicate = json!([team(), team()]).to_string();
    for (bindings, reason) in [
        ("not json".to_owned(), "are not JSON"),
        (json!({"id": "team"}).to_string(), "must be a JSON array"),
        (json!([extra]).to_string(), "malformed"),
        (json!([bad_target]).to_string(), "Slack channel ID"),
        (duplicate, "unique"),
    ] {
        let err = fx
            .set("izzie", &revision, &bindings)
            .await
            .expect_err("refused");
        assert_eq!(err.kind(), Some("invalid"), "{bindings}: {err}");
        assert!(err.to_string().contains(reason), "{bindings}: {err}");
    }
    // The bindings come on stdin only: a `set` with none is a usage error.
    let err = fx
        .run(
            "set",
            &["--assistant", "izzie", "--revision", &revision],
            None,
        )
        .await
        .expect_err("no stdin");
    assert!(matches!(err, SettingsError::Usage(_)), "{err}");
    assert_absent(&fx.channels_file("izzie"));
}

#[tokio::test]
async fn the_generic_assistant_cannot_save_channels() {
    // The generic home and agent both exist; the save is refused anyway.
    let fx = Fixture::new(&[GENERIC_ID], &[GENERIC_ID]);
    let bindings = json!([team()]).to_string();
    let revision = revision_of("[]");
    let err = fx
        .set(GENERIC_ID, &revision, &bindings)
        .await
        .expect_err("generic");
    assert_eq!(err.kind(), Some("invalid"), "{err}");
    assert!(err.to_string().contains("generic"), "{err}");
    let id = AssistantInstanceId::new(GENERIC_ID).expect("id");
    let err = set_at(&fx.dirs, &id, &[], &revision, &bindings)
        .await
        .expect_err("generic, library form");
    assert!(err.to_string().contains("generic"), "{err}");
    assert_absent(&fx.channels_file(GENERIC_ID));
}

#[tokio::test]
async fn an_unknown_assistant_is_not_found() {
    // `ghost` has no home; `solo` has a home and no agent.
    let fx = Fixture::new(&["solo"], &[]);
    let revision = revision_of("[]");
    for id in ["ghost", "solo"] {
        let err = fx.get(id).await.expect_err("no such assistant");
        assert_eq!(err.kind(), Some("not_found"), "{id}: {err}");
        let err = fx
            .set(id, &revision, "[]")
            .await
            .expect_err("no such assistant");
        assert_eq!(err.kind(), Some("not_found"), "{id}: {err}");
        assert_absent(&fx.channels_file(id));
    }
}

/// #14066 review HIGH: a `config.toml` that exists but does not parse fails
/// the read instead of answering with the harness channels missing.
#[tokio::test]
async fn an_unparsable_global_config_fails_the_channels_read() {
    let _guard = crate::test_env::lock_home();
    let home = tempfile::tempdir().expect("tempdir");
    let app = crate::assistants::app_dir(home.path());
    std::fs::create_dir_all(app.join("agents")).expect("mkdir agents");
    std::fs::write(app.join("agents/solo.toml"), "[agent]\nname = 'solo'\n").expect("agent");
    std::fs::write(app.join("config.toml"), "[[channels]\nid = 'team'\n").expect("config");
    let root = home.path().join("assistants");
    std::fs::create_dir_all(root.join("solo")).expect("mkdir home");
    let before = std::env::var_os("HOME");
    // SAFETY: `lock_home` serializes every test that changes HOME.
    unsafe { std::env::set_var("HOME", home.path()) };
    let words = vec!["--assistant".to_owned(), "solo".to_owned()];
    let mut flags = parse_flags(&words).expect("flags");
    let answer = run(&root, "get", &mut flags).await;
    // SAFETY: as above.
    unsafe {
        match before {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
    }
    let err = answer.expect_err("a broken config.toml is an error, not an empty list");
    assert!(matches!(err, SettingsError::Failed(_)), "{err}");
    assert!(err.to_string().contains("config"), "{err}");
}

/// #14066 review MEDIUM: the read error names the config path and the
/// parser's first line only, never the broken source line, which can hold a
/// token and reaches ta's stderr and the console log.
#[tokio::test]
async fn an_unparsable_global_config_error_does_not_quote_the_line() {
    let _guard = crate::test_env::lock_home();
    let home = tempfile::tempdir().expect("tempdir");
    let app = crate::assistants::app_dir(home.path());
    std::fs::create_dir_all(app.join("agents")).expect("mkdir agents");
    std::fs::write(app.join("agents/solo.toml"), "[agent]\nname = 'solo'\n").expect("agent");
    let config = app.join("config.toml");
    std::fs::write(&config, "token = \"SECRET-MARKER-123\" oops\n").expect("config");
    let root = home.path().join("assistants");
    std::fs::create_dir_all(root.join("solo")).expect("mkdir home");
    let before = std::env::var_os("HOME");
    // SAFETY: `lock_home` serializes every test that changes HOME.
    unsafe { std::env::set_var("HOME", home.path()) };
    let words = vec!["--assistant".to_owned(), "solo".to_owned()];
    let mut flags = parse_flags(&words).expect("flags");
    let answer = run(&root, "get", &mut flags).await;
    // SAFETY: as above.
    unsafe {
        match before {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
    }
    let text = answer
        .expect_err("a broken config.toml is an error")
        .to_string();
    assert!(!text.contains("SECRET-MARKER-123"), "{text}");
    assert!(text.contains(&config.display().to_string()), "{text}");
}
