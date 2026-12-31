//! `ta settings channels` (#14066) over temp homes and a temp agents dir.
//!
//! What: every case writes its own fixture files; nothing sends a message,
//! reads a credential or creates a grant.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;
use crate::settings::cli::parse_flags;

/// A temp tree: assistant homes `ids` under `assistants/`, and an agent
/// file `agents/<id>.toml` for each of `agents`.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    dirs: Vec<PathBuf>,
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
        }
    }

    fn channels_file(&self, name: &str) -> PathBuf {
        self.dirs[0].join(format!("{name}.channels.json"))
    }

    async fn run(&self, verb: &str, words: &[&str]) -> Result<Value, SettingsError> {
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        let mut flags = parse_flags(&words).expect("flags");
        run_at(&self.root, &self.dirs, &[], verb, &mut flags).await
    }
}

/// One Slack binding, as a client sends it.
fn team() -> Value {
    json!({"id": "team", "name": "Team", "provider": "slack", "target": "C123456",
           "enabled": true, "send_enabled": true})
}

fn assert_absent(path: &Path) {
    assert!(!path.exists(), "nothing written: {}", path.display());
}

#[tokio::test]
async fn channels_get_reads_the_saved_bindings() {
    let fx = Fixture::new(&["izzie"], &["izzie"]);
    let stored = json!([team()]).to_string();
    std::fs::write(fx.channels_file("izzie"), &stored).expect("seed");
    let view = fx
        .run("get", &["--assistant", "izzie"])
        .await
        .expect("view");
    assert_eq!(view["instance"], "izzie");
    assert_eq!(view["revision"], json!(revision_of(&stored)));
    assert_eq!(
        view["entries"],
        json!([{"id": "team", "title": "Team", "detail": "Slack C123456",
                "enabled": true, "send_enabled": true, "receive_enabled": false}])
    );
    assert_eq!(view["bindings"][0]["target"], "C123456");
    assert_eq!(view["inert_overlays"], json!([]));
}

#[tokio::test]
async fn channels_set_then_get_returns_the_saved_value() {
    let fx = Fixture::new(&["izzie"], &["izzie"]);
    let empty = fx
        .run("get", &["--assistant", "izzie"])
        .await
        .expect("empty view");
    assert_eq!(empty["entries"], json!([]));
    let revision = empty["revision"].as_str().expect("revision").to_owned();
    let bindings = json!([team()]).to_string();
    let saved = fx
        .run(
            "set",
            &[
                "--assistant",
                "izzie",
                "--revision",
                &revision,
                "--bindings",
                &bindings,
            ],
        )
        .await
        .expect("saved");
    assert_ne!(
        saved["revision"],
        json!(revision),
        "a save moves the revision"
    );
    let reread = fx
        .run("get", &["--assistant", "izzie"])
        .await
        .expect("reread");
    assert_eq!(reread, saved, "a later get returns what the save answered");
    assert_eq!(reread["entries"][0]["id"], "team");
    assert!(fx.channels_file("izzie").is_file(), "persisted");

    // The old revision is now stale, and the stale save writes nothing.
    let before = std::fs::read_to_string(fx.channels_file("izzie")).expect("read");
    let err = fx
        .run(
            "set",
            &[
                "--assistant",
                "izzie",
                "--revision",
                &revision,
                "--bindings",
                "[]",
            ],
        )
        .await
        .expect_err("stale");
    assert_eq!(err.kind(), Some("stale_revision"), "{err}");
    let after = std::fs::read_to_string(fx.channels_file("izzie")).expect("read");
    assert_eq!(before, after);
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
        ("not json".to_owned(), "is not JSON"),
        (json!({"id": "team"}).to_string(), "must be a JSON array"),
        (json!([extra]).to_string(), "malformed"),
        (json!([bad_target]).to_string(), "Slack channel ID"),
        (duplicate, "unique"),
    ] {
        let err = fx
            .run(
                "set",
                &[
                    "--assistant",
                    "izzie",
                    "--revision",
                    &revision,
                    "--bindings",
                    &bindings,
                ],
            )
            .await
            .expect_err("refused");
        assert_eq!(err.kind(), Some("invalid"), "{bindings}: {err}");
        assert!(err.to_string().contains(reason), "{bindings}: {err}");
    }
    assert_absent(&fx.channels_file("izzie"));
}

#[tokio::test]
async fn the_generic_assistant_cannot_save_channels() {
    // The generic home and agent both exist; the save is refused anyway.
    let fx = Fixture::new(&[GENERIC_ID], &[GENERIC_ID]);
    let bindings = json!([team()]).to_string();
    let revision = revision_of("[]");
    let err = fx
        .run(
            "set",
            &[
                "--assistant",
                GENERIC_ID,
                "--revision",
                &revision,
                "--bindings",
                &bindings,
            ],
        )
        .await
        .expect_err("generic");
    assert_eq!(err.kind(), Some("invalid"), "{err}");
    assert!(err.to_string().contains("generic"), "{err}");
    let id = AssistantInstanceId::new(GENERIC_ID).expect("id");
    let err = set_at(&fx.dirs, &id, &revision, &bindings)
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
        let err = fx
            .run("get", &["--assistant", id])
            .await
            .expect_err("no such assistant");
        assert_eq!(err.kind(), Some("not_found"), "{id}: {err}");
        let err = fx
            .run(
                "set",
                &[
                    "--assistant",
                    id,
                    "--revision",
                    &revision,
                    "--bindings",
                    "[]",
                ],
            )
            .await
            .expect_err("no such assistant");
        assert_eq!(err.kind(), Some("not_found"), "{id}: {err}");
        assert_absent(&fx.channels_file(id));
    }
}
