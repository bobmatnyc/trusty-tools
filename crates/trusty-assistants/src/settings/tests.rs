//! Tests for `ta settings` (#14063). Every case runs in its own temp tree and
//! reads no user file and no daemon.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;

/// A temp assistants root holding the homes `ids`, each with its directory.
fn root_with(ids: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("assistants");
    for id in ids {
        std::fs::create_dir_all(root.join(id)).expect("mkdir home");
    }
    (dir, root)
}

fn home(root: &Path, id: &str) -> AssistantHome {
    instance_home(root, id).expect("home exists")
}

/// A fresh, canonical directory to serve as a project.
fn project_dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let canonical = dir.path().canonicalize().expect("canonical");
    (dir, canonical)
}

#[test]
fn every_refusal_kind_leads_its_message() {
    let cases = [
        (SettingsError::Invalid("x".into()), Some("invalid")),
        (SettingsError::NotFound("x".into()), Some("not_found")),
        (
            SettingsError::StaleRevision("project"),
            Some("stale_revision"),
        ),
        (SettingsError::Claimed("x".into()), Some("claimed")),
        (SettingsError::Duplicate("x".into()), Some("duplicate")),
        (SettingsError::Unavailable("x".into()), Some("unavailable")),
        (SettingsError::PalaceMissing("x"), Some("palace_missing")),
        (SettingsError::PalaceRefused("x"), Some("palace_refused")),
        (SettingsError::Timeout("x"), Some("timeout")),
        (SettingsError::Failed("x".into()), None),
    ];
    for (error, kind) in cases {
        assert_eq!(error.kind(), kind, "{error:?}");
        assert_eq!(error.is_refusal(), kind.is_some(), "{error:?}");
        if let Some(kind) = kind {
            assert!(
                error.to_string().starts_with(&format!("{kind}: ")),
                "{error}"
            );
        }
    }
    let usage = SettingsError::Usage("bad".into()).to_string();
    assert!(usage.starts_with("invalid: bad\n\n"), "{usage}");
    assert_eq!(EXIT_REFUSED, crate::plan::EXIT_REFUSED);
}

#[test]
fn the_revision_is_the_sha256_of_the_content() {
    assert_eq!(
        revision_of(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_ne!(revision_of("a"), revision_of("b"));
}

#[test]
fn an_unknown_instance_is_not_found() {
    let (_dir, root) = root_with(&["izzie"]);
    let err = instance_home(&root, "ghost").expect_err("no such home");
    assert_eq!(err.kind(), Some("not_found"), "{err}");
    let err = instance_home(&root, "../izzie").expect_err("not an id");
    assert_eq!(err.kind(), Some("invalid"), "{err}");
}

/// Hold `path`'s write lock while `race` runs on another thread, write
/// `winner` to `path` under that lock, then release it; `race`'s result.
///
/// Why: #14063 — a writer that compared the revision outside the lock has
/// done so by the time the lock is released, so it overwrites the winner; a
/// writer that compares under the lock reads the winner and refuses.
// #14069: also the owner project list's race case.
pub(super) fn lose_a_race<T: Send + 'static>(
    path: &Path,
    winner: &str,
    race: impl FnOnce() -> T + Send + 'static,
) -> T {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(PathBuf::from(lock))
        .expect("open the lock file");
    fs4::FileExt::lock(&file).expect("take the lock");
    let racer = std::thread::spawn(race);
    // Long enough for the racer to reach the lock; a check outside it is done.
    std::thread::sleep(std::time::Duration::from_millis(200));
    std::fs::write(path, winner).expect("the winner writes");
    fs4::FileExt::unlock(&file).expect("release the lock");
    racer.join().expect("the racer finishes")
}

mod project_tests {
    use super::*;

    #[test]
    fn an_unset_project_reads_unset_with_a_revision() {
        let (_dir, root) = root_with(&["izzie"]);
        let view = project::view(&root, &home(&root, "izzie")).expect("view");
        assert_eq!(
            view,
            json!({
                "revision": revision_of(""), "instance": "izzie",
                "project_dir": null, "state": "unset", "claimed_by": null,
            })
        );
    }

    #[test]
    fn set_writes_the_dir_and_returns_a_new_revision() {
        let (_dir, root) = root_with(&["izzie"]);
        let (_p, dir) = project_dir();
        let izzie = home(&root, "izzie");
        let before = project::view(&root, &izzie).expect("view");
        let after = project::set(
            &root,
            &izzie,
            &dir,
            before["revision"].as_str().expect("rev"),
        )
        .expect("set");
        assert_eq!(after["state"], "ok");
        assert_eq!(after["project_dir"], &*dir.to_string_lossy());
        assert_ne!(after["revision"], before["revision"]);
        assert_eq!(after, project::view(&root, &izzie).expect("view again"));
    }

    #[test]
    fn a_stale_revision_is_refused_and_writes_nothing() {
        let (_dir, root) = root_with(&["izzie"]);
        let (_p, dir) = project_dir();
        let izzie = home(&root, "izzie");
        let err = project::set(&root, &izzie, &dir, "stale").expect_err("stale");
        assert_eq!(err.kind(), Some("stale_revision"), "{err}");
        assert!(
            !izzie.config_path().exists(),
            "a refused set writes nothing"
        );
    }

    #[test]
    fn a_dir_another_instance_claims_is_refused() {
        let (_dir, root) = root_with(&["izzie", "cto"]);
        let (_p, dir) = project_dir();
        let cto = home(&root, "cto");
        std::fs::write(
            cto.config_path(),
            format!("id = \"cto\"\nproject_dir = \"{}\"\n", dir.display()),
        )
        .expect("write cto config");
        let izzie = home(&root, "izzie");
        let err = project::set(&root, &izzie, &dir, &revision_of("")).expect_err("claimed");
        assert_eq!(err.kind(), Some("claimed"), "{err}");
        assert!(
            !izzie.config_path().exists(),
            "a refused set writes nothing"
        );
        let view = project::view(&root, &cto).expect("cto view");
        assert_eq!(view["state"], "ok");
        assert_eq!(view["claimed_by"], Value::Null);
    }

    #[test]
    fn a_missing_project_dir_reads_missing() {
        let (_dir, root) = root_with(&["izzie"]);
        let izzie = home(&root, "izzie");
        let gone = root.join("gone");
        std::fs::write(
            izzie.config_path(),
            format!("id = \"izzie\"\nproject_dir = \"{}\"\n", gone.display()),
        )
        .expect("write config");
        let view = project::view(&root, &izzie).expect("view");
        assert_eq!(view["state"], "missing");
        assert_eq!(view["project_dir"], &*gone.to_string_lossy());
        let err = skills::view(&izzie).expect_err("a read needing the dir refuses");
        assert_eq!(err.kind(), Some("invalid"), "{err}");
    }

    #[test]
    fn a_lost_race_is_stale_and_keeps_the_winner() {
        let (_dir, root) = root_with(&["izzie"]);
        let (_p, dir) = project_dir();
        let izzie = home(&root, "izzie");
        let read = revision_of("");
        let winner = "id = \"izzie\"\ndisplay_name = \"Winner\"\n";
        let (r, h) = (root.clone(), izzie.clone());
        let result = lose_a_race(&izzie.config_path(), winner, move || {
            project::set(&r, &h, &dir, &read)
        });
        let err = result.expect_err("the loser must not write");
        assert_eq!(err.kind(), Some("stale_revision"), "{err}");
        assert_eq!(
            std::fs::read_to_string(izzie.config_path()).expect("read"),
            winner
        );
    }
}

mod profile_tests {
    use super::*;
    use crate::settings::profile::{ProfileField, patch_at, view_at};

    fn profile_file(body: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("user.toml");
        std::fs::write(&path, body).expect("write profile");
        (dir, path)
    }

    const BODY: &str = "name = \"Sam\"\nemail = \"sam@example.com\"\ncreated_at = \"2026-01-01\"\n";

    #[test]
    fn a_missing_profile_is_not_found() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = view_at(&dir.path().join("user.toml")).expect_err("absent");
        assert_eq!(err.kind(), Some("not_found"), "{err}");
    }

    #[test]
    fn a_malformed_profile_is_a_failure() {
        let (_dir, path) = profile_file("name = [unclosed");
        let err = view_at(&path).expect_err("malformed");
        assert_eq!(err.kind(), None, "a failure, not a refusal: {err}");
    }

    #[test]
    fn patch_changes_only_the_given_fields() {
        let (_dir, path) = profile_file(BODY);
        let before = view_at(&path).expect("view");
        assert_eq!(before["revision"], revision_of(BODY));
        assert_eq!(before["timezone"], Value::Null);
        let after = patch_at(
            &path,
            &revision_of(BODY),
            &[
                (ProfileField::Name, " Sam Lee ".into()),
                (ProfileField::Timezone, "America/New_York".into()),
            ],
        )
        .expect("patch");
        assert_eq!(after["name"], "Sam Lee");
        assert_eq!(after["timezone"], "America/New_York");
        assert_eq!(after["email"], "sam@example.com");
        assert_eq!(after["created_at"], "2026-01-01");
        assert_ne!(after["revision"], before["revision"]);
        assert_eq!(after, view_at(&path).expect("view again"));
    }

    #[test]
    fn a_stale_profile_revision_is_refused_and_writes_nothing() {
        let (_dir, path) = profile_file(BODY);
        let err = patch_at(&path, "stale", &[(ProfileField::Name, "X".into())]).expect_err("stale");
        assert_eq!(err.kind(), Some("stale_revision"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), BODY);
    }

    #[test]
    fn blank_values_and_bad_zones_are_refused() {
        let (_dir, path) = profile_file(BODY);
        let rev = revision_of(BODY);
        for changes in [
            vec![(ProfileField::Email, "  ".to_owned())],
            vec![(ProfileField::Timezone, "Mars/Base".to_owned())],
            vec![],
        ] {
            let err = patch_at(&path, &rev, &changes).expect_err("refused");
            assert_eq!(err.kind(), Some("invalid"), "{changes:?}: {err}");
        }
        assert_eq!(std::fs::read_to_string(&path).expect("read"), BODY);
    }

    #[test]
    fn a_lost_profile_race_is_stale_and_keeps_the_winner() {
        let (_dir, path) = profile_file(BODY);
        let read = revision_of(BODY);
        let winner = "name = \"Winner\"\ncreated_at = \"2026-01-01\"\n";
        let target = path.clone();
        let result = lose_a_race(&path, winner, move || {
            patch_at(&target, &read, &[(ProfileField::Name, "Loser".into())])
        });
        let err = result.expect_err("the loser must not write");
        assert_eq!(err.kind(), Some("stale_revision"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), winner);
    }
}

mod sign_ins_tests {
    use super::*;
    use crate::assistants::AssistantInstanceId;
    use crate::settings::sign_ins::from_channel_view;

    fn izzie() -> AssistantInstanceId {
        AssistantInstanceId::new("izzie").expect("id")
    }

    #[test]
    fn the_accounts_list_passes_through() {
        let accounts = json!([{"provider": "gworkspace", "identity": "work",
                               "state": "signed_in", "cause": null}]);
        let view = json!({"agent": "izzie", "revision": "r", "accounts": accounts});
        let served = from_channel_view(&izzie(), Ok(view)).expect("served");
        assert_eq!(served, json!({"instance": "izzie", "accounts": accounts}));
    }

    #[test]
    fn an_unknown_agent_is_not_found() {
        let err = from_channel_view(
            &izzie(),
            Err((404, json!({"error": "Assistant not found"}))),
        )
        .expect_err("404");
        assert_eq!(err.kind(), Some("not_found"), "{err}");
    }

    #[test]
    fn a_failed_read_is_a_failure_not_an_empty_list() {
        let err = from_channel_view(&izzie(), Err((500, json!({"error": "unreadable"}))))
            .expect_err("500");
        assert_eq!(err.kind(), None, "{err}");
        let err = from_channel_view(&izzie(), Ok(json!({"agent": "izzie"}))).expect_err("no list");
        assert_eq!(err.kind(), None, "{err}");
    }
}

mod indexes_tests {
    use super::*;
    use crate::settings::indexes::{row, select};

    #[test]
    fn only_indexes_in_the_project_and_the_pin_are_kept() {
        let listed = json!({"indexes": [
            {"id": "proj", "root_path": "/work/proj"},
            {"id": "proj-docs", "root_path": "/work/proj/docs"},
            {"id": "sibling", "root_path": "/work/project-two"},
            {"id": "okg", "root_path": "/srv/okg"},
        ]});
        let kept = select(&listed, Path::new("/work/proj"), Some("okg")).expect("select");
        let ids: Vec<&str> = kept.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["okg", "proj", "proj-docs"]);
        let kept = select(&listed, Path::new("/work/proj"), Some("unlisted")).expect("select");
        assert!(
            kept.contains(&("unlisted".to_owned(), String::new())),
            "{kept:?}"
        );
    }

    #[test]
    fn a_listing_without_indexes_is_a_failure() {
        let err = select(&json!({"error": "x"}), Path::new("/work"), None).expect_err("no list");
        assert_eq!(err.kind(), None, "{err}");
    }

    #[test]
    fn a_row_reports_state_chunks_and_a_failed_status() {
        let ok = row(
            "proj",
            "/work/proj",
            true,
            Ok(json!({"status": "ready", "chunk_count": 7})),
        );
        assert_eq!(
            ok,
            json!({"index_id": "proj", "root_path": "/work/proj", "state": "ready",
                   "pinned": true, "chunk_count": 7})
        );
        let failed = row("proj", "/work/proj", false, Err("no daemon".into()));
        assert_eq!(failed["state"], "unavailable");
        assert_eq!(failed["chunk_count"], Value::Null);
    }
}

mod skills_tests {
    use super::*;
    use crate::settings::skills::scan;

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    }

    #[test]
    fn both_roots_are_listed_with_frontmatter() {
        let (_p, dir) = project_dir();
        write(
            &dir.join(".claude/skills/guide/SKILL.md"),
            "---\nname: Guide\ndescription: \"How we work\"\n---\nbody\n",
        );
        write(&dir.join("skills/plain/SKILL.md"), "no frontmatter\n");
        write(&dir.join("skills/README.md"), "not a skill\n");
        std::fs::create_dir_all(dir.join("skills/empty")).expect("mkdir");
        let skills = scan(&dir).expect("scan");
        assert_eq!(
            skills,
            vec![
                json!({"name": "Guide", "description": "How we work", "source": "claude",
                       "path": ".claude/skills/guide/SKILL.md"}),
                json!({"name": "plain", "description": null, "source": "project",
                       "path": "skills/plain/SKILL.md"}),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_skill_outside_the_project_is_not_listed() {
        let (_p, dir) = project_dir();
        let (_o, outside) = project_dir();
        write(&outside.join("secret/SKILL.md"), "---\nname: Secret\n---\n");
        std::fs::create_dir_all(dir.join("skills")).expect("mkdir");
        std::os::unix::fs::symlink(outside.join("secret"), dir.join("skills/secret"))
            .expect("symlink");
        assert_eq!(scan(&dir).expect("scan"), Vec::<Value>::new());
    }

    #[test]
    fn an_unreadable_skill_root_is_a_failure() {
        let (_p, dir) = project_dir();
        write(&dir.join("skills"), "a file where the folder should be\n");
        let err = scan(&dir).expect_err("unreadable root");
        assert_eq!(err.kind(), None, "{err}");
    }
}

mod cli_tests {
    use super::*;
    use crate::settings::cli::{dispatch, parse_flags};

    fn words(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn flags_take_one_verbatim_value_each() {
        let flags = parse_flags(&words(&["--name", "--odd", "--revision", "r"])).expect("flags");
        assert_eq!(flags.get("--name").map(String::as_str), Some("--odd"));
        assert_eq!(flags.get("--revision").map(String::as_str), Some("r"));
        for bad in [
            &["--name"][..],
            &["name", "x"][..],
            &["--name", "a", "--name", "b"][..],
        ] {
            let err = parse_flags(&words(bad)).expect_err("usage");
            assert_eq!(err.kind(), Some("invalid"), "{bad:?}: {err}");
        }
    }

    #[tokio::test]
    async fn a_malformed_line_is_a_usage_error_before_any_read() {
        for bad in [
            &["project"][..],
            &["nonsense", "get"][..],
            &["profile", "drop"][..],
        ] {
            let err = dispatch(&words(bad)).await.expect_err("usage");
            assert!(matches!(err, SettingsError::Usage(_)), "{bad:?}: {err}");
        }
    }
}
