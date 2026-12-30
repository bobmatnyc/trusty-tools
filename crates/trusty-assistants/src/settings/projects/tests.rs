//! Tests for the owner-made project list (#14069). Every case runs in its own
//! temp tree and reads no user file.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;
use crate::settings::cli::parse_flags;
use crate::settings::tests::lose_a_race;

/// A temp tree: the owner file's path, an assistants root holding `ids`, and
/// a canonical work directory with the subfolders `a` and `b`.
struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    root: PathBuf,
    work: PathBuf,
}

fn fixture(ids: &[&str]) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("assistants");
    for id in ids {
        std::fs::create_dir_all(root.join(id)).expect("mkdir home");
    }
    let work = dir.path().join("work");
    for sub in ["a", "b"] {
        std::fs::create_dir_all(work.join(sub)).expect("mkdir work");
    }
    let work = work.canonicalize().expect("canonical");
    let path = dir.path().join("data").join(OWNER_PROJECTS_FILE);
    Fixture {
        _dir: dir,
        path,
        root,
        work,
    }
}

fn text(path: &Path) -> String {
    path.to_str().expect("utf-8 path").to_owned()
}

impl Fixture {
    fn create(&self, title: &str, roots: &[&Path]) -> Result<Value, SettingsError> {
        let roots = roots.iter().map(|r| text(r)).collect();
        let action = Action::Create {
            title: title.to_owned(),
            roots,
        };
        set_at(&self.path, &self.root, action, None)
    }

    fn update(&self, id: &Value, revision: &Value, change: Change) -> Result<Value, SettingsError> {
        let id = id.as_str().expect("id").to_owned();
        let action = Action::Update { id, change };
        set_at(&self.path, &self.root, action, revision.as_str())
    }

    /// [`Self::update`] with the clock held at `now`.
    fn update_at(
        &self,
        id: &Value,
        revision: &Value,
        change: Change,
        now: DateTime<Utc>,
    ) -> Result<Value, SettingsError> {
        let id = id.as_str().expect("id").to_owned();
        let action = Action::Update { id, change };
        set_with_clock(&self.path, &self.root, action, revision.as_str(), || now)
    }

    /// [`Self::one`] with the clock held at `now`.
    fn one_at(&self, now: DateTime<Utc>) -> Value {
        let action = Action::Create {
            title: "Trusty".into(),
            roots: vec![text(&self.work.join("a"))],
        };
        set_with_clock(&self.path, &self.root, action, None, || now).expect("create")
    }

    /// Put `bytes` at the owner file's path.
    fn write_raw(&self, bytes: &[u8]) {
        std::fs::create_dir_all(self.path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&self.path, bytes).expect("write");
    }

    /// One project made with root `a`; its view.
    fn one(&self) -> Value {
        self.create("Trusty", &[&self.work.join("a")])
            .expect("create")
    }

    fn file(&self) -> String {
        std::fs::read_to_string(&self.path).expect("read the owner file")
    }
}

#[test]
fn create_returns_a_random_id_and_the_full_project() {
    let f = fixture(&[]);
    let made = f.one();
    let id = made["id"].as_str().expect("id");
    assert!(id.starts_with("prj_") && id.len() == 36, "{id}");
    assert!(!id.contains("Trusty") && !id.contains("work"), "{id}");
    assert_eq!(made["title"], "Trusty");
    assert_eq!(made["hidden"], false);
    assert_eq!(made["roots"], json!([text(&f.work.join("a"))]));
    assert_eq!(made["assistants"], json!([]));
    assert_eq!(made["revision"], revision_of(&f.file()));
    assert_eq!(made["created_at"], made["updated_at"]);
    let again = f.create("Trusty", &[]).expect("same title again");
    assert_ne!(again["id"], made["id"], "the id never comes from the title");
    assert_eq!(get_at(&f.path, id).expect("get")["title"], "Trusty");
}

/// #14069: `YYYY-MM-DDTHH:MM:SSZ`, no fractional second, in the answer and the file.
#[test]
fn timestamps_are_whole_seconds_utc() {
    let f = fixture(&[]);
    let made = f.one();
    let at = made["created_at"].as_str().expect("created_at");
    let shape =
        at.len() == 20 && at.ends_with('Z') && at.as_bytes()[10] == b'T' && !at.contains('.');
    assert!(shape, "{at}");
    assert_eq!(made["updated_at"], made["created_at"]);
    assert!(
        f.file().contains(&format!("\"created_at\": \"{at}\"")),
        "{}",
        f.file()
    );
    let parsed = DateTime::parse_from_rfc3339(at).expect("RFC 3339");
    assert_eq!(parsed.timestamp_subsec_nanos(), 0);
}

#[test]
fn list_includes_hidden_projects_flagged() {
    let f = fixture(&[]);
    assert_eq!(list_at(&f.path).expect("no file"), json!({"projects": []}));
    let made = f.one();
    let hidden = f
        .update(&made["id"], &made["revision"], Change::Hide)
        .expect("hide");
    assert_eq!(hidden["hidden"], true);
    let list = list_at(&f.path).expect("list");
    assert_eq!(list, json!({ "projects": [hidden] }));
}

#[test]
fn a_malformed_list_is_a_failure_not_an_empty_list() {
    let f = fixture(&[]);
    std::fs::create_dir_all(f.path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&f.path, "{not json").expect("write");
    let err = list_at(&f.path).expect_err("a malformed file");
    assert_eq!(err.kind(), None, "{err}");
    let err = f
        .create("x", &[])
        .expect_err("no write over a malformed file");
    assert_eq!(err.kind(), None, "{err}");
    assert_eq!(f.file(), "{not json");
}

#[test]
fn the_owner_file_is_not_the_discovered_registry() {
    let home = Path::new("/srv/someone");
    let owner = owner_projects_path_under(home);
    assert_eq!(owner, home.join(".trusty-agents/owner-projects.json"));
    assert_ne!(owner, home.join(".trusty-agents/projects.json"));
}

/// AC 1: entries the discovered registry holds — the filesystem root, the
/// home and temp directories, a duplicate — never appear in the owner list.
#[test]
fn a_discovered_entry_never_appears() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path();
    let app = crate::assistants::app_dir(home);
    std::fs::create_dir_all(&app).expect("mkdir");
    let entry = |p: &str| json!({"path": p, "name": p, "last_run": null, "status": "active"});
    let tmp = text(&std::env::temp_dir());
    let discovered = json!({"/": entry("/"), text(home): entry(&text(home)),
                            tmp.clone(): entry(&tmp), "/dup": entry("/"), "/dup/": entry("/")});
    std::fs::write(app.join("projects.json"), discovered.to_string()).expect("write");
    let owner = owner_projects_path_under(home);
    assert_eq!(list_at(&owner).expect("list"), json!({"projects": []}));
    let made = set_at(
        &owner,
        home,
        Action::Create {
            title: "Mine".into(),
            roots: vec![],
        },
        None,
    )
    .expect("create");
    assert_eq!(
        list_at(&owner).expect("list"),
        json!({ "projects": [made] })
    );
}

#[test]
fn get_returns_one_project_and_an_unknown_id_is_not_found() {
    let f = fixture(&[]);
    let made = f.one();
    let id = made["id"].as_str().expect("id");
    assert_eq!(get_at(&f.path, id).expect("get"), made);
    let err = get_at(&f.path, "prj_ghost").expect_err("unknown");
    assert_eq!(err.kind(), Some("not_found"), "{err}");
}

#[test]
fn an_unknown_id_is_not_found() {
    let f = fixture(&[]);
    let made = f.one();
    let ghost = json!("prj_ghost");
    let err = f
        .update(&ghost, &made["revision"], Change::Hide)
        .expect_err("unknown id");
    assert_eq!(err.kind(), Some("not_found"), "{err}");
}

#[test]
fn a_stale_revision_is_refused_and_writes_nothing() {
    let f = fixture(&[]);
    let made = f.one();
    let before = f.file();
    for change in [Change::Rename("New".into()), Change::Hide] {
        let err = f
            .update(&made["id"], &json!("stale"), change)
            .expect_err("stale");
        assert_eq!(err.kind(), Some("stale_revision"), "{err}");
    }
    assert_eq!(f.file(), before, "a refused write changes nothing");
}

#[test]
fn an_update_without_a_revision_is_invalid() {
    let f = fixture(&[]);
    let made = f.one();
    let err = f
        .update(&made["id"], &Value::Null, Change::Show)
        .expect_err("no revision");
    assert_eq!(err.kind(), Some("invalid"), "{err}");
}

#[test]
fn a_lost_race_is_stale_and_keeps_the_winner() {
    let f = fixture(&[]);
    let made = f.one();
    let winner = f.file().replace("\"Trusty\"", "\"Winner\"");
    let (path, root) = (f.path.clone(), f.root.clone());
    let id = made["id"].as_str().expect("id").to_owned();
    let revision = made["revision"].as_str().expect("rev").to_owned();
    let lost = lose_a_race(&f.path, &winner, move || {
        let change = Change::Rename("Loser".into());
        set_at(
            &path,
            &root,
            Action::Update { id, change },
            Some(revision.as_str()),
        )
    });
    let err = lost.expect_err("the racer compared under the lock");
    assert_eq!(err.kind(), Some("stale_revision"), "{err}");
    assert_eq!(f.file(), winner);
}

fn instant(raw: &str) -> DateTime<Utc> {
    raw.parse().expect("RFC 3339")
}

/// #14120: the four steps of the issue, all at one instant.
#[test]
fn hide_then_show_at_one_instant_never_repeats_a_revision() {
    let f = fixture(&[]);
    let now = instant("2026-12-25T10:00:00Z");
    let made = f.one_at(now);
    let id = &made["id"];
    let hidden = f
        .update_at(id, &made["revision"], Change::Hide, now)
        .expect("hide");
    let shown = f
        .update_at(id, &hidden["revision"], Change::Show, now)
        .expect("show");
    assert_ne!(
        shown["revision"], made["revision"],
        "show returned the list to its revision before hide"
    );
    assert_ne!(shown["revision"], hidden["revision"]);
    assert_ne!(hidden["revision"], made["revision"]);
    assert_eq!(shown["revision"], revision_of(&f.file()));
    let before = f.file();
    for old in [&made["revision"], &hidden["revision"]] {
        let err = f
            .update_at(id, old, Change::Rename("stale".into()), now)
            .expect_err("an earlier revision");
        assert_eq!(err.kind(), Some("stale_revision"), "{err}");
    }
    assert_eq!(f.file(), before, "a refused write changes nothing");
}

/// #14120: every inverse pair and a no-op, with the clock held still and with
/// the clock stepping back to an instant it had before.
#[test]
fn inverse_and_no_op_writes_never_repeat_a_revision() {
    let t0 = instant("2026-12-25T10:00:00Z");
    let t1 = instant("2026-12-25T10:00:01Z");
    for there in [t0, t1] {
        let f = fixture(&["izzie"]);
        let (a, b) = (text(&f.work.join("a")), text(&f.work.join("b")));
        let made = f.one_at(t0);
        let mut issued = vec![made["revision"].clone()];
        let pairs = [
            (Change::Hide, Change::Show),
            (
                Change::Rename("Other".into()),
                Change::Rename("Trusty".into()),
            ),
            (Change::Link("izzie".into()), Change::Unlink("izzie".into())),
            (Change::AddRoot(b.clone()), Change::RemoveRoot(b)),
            (Change::RemoveRoot(a.clone()), Change::AddRoot(a)),
            (Change::Show, Change::Show),
        ];
        for (forth, back) in pairs {
            for (change, now) in [(forth, there), (back, t0)] {
                let step = format!("{change:?} at {now}");
                let last = issued.last().expect("a revision").clone();
                let next = f
                    .update_at(&made["id"], &last, change, now)
                    .expect("update");
                assert_eq!(next["revision"], revision_of(&f.file()), "{step}");
                assert!(
                    !issued.contains(&next["revision"]),
                    "{step} repeated a revision"
                );
                issued.push(next["revision"].clone());
            }
        }
    }
}

/// #14120: an older `ta` keeps only the fields it knows when it rewrites the
/// file. That loss must not lead this `ta` to issue a revision twice.
#[test]
fn a_rewrite_by_an_older_ta_never_repeats_an_issued_revision() {
    #[derive(Serialize, Deserialize)]
    struct OlderFile {
        projects: Vec<Project>,
    }
    let f = fixture(&[]);
    let now = instant("2026-12-25T10:00:00Z");
    let made = f.one_at(now);
    let id = &made["id"];
    let mut issued = vec![made["revision"].clone()];
    for change in [Change::Hide, Change::Show, Change::Hide, Change::Show] {
        let current = json!(revision_of(&f.file()));
        let next = f
            .update_at(id, &current, change, now)
            .expect("update after the older rewrite");
        assert!(
            !issued.contains(&next["revision"]),
            "a revision was issued twice"
        );
        issued.push(next["revision"].clone());
        let older: OlderFile = serde_json::from_str(&f.file()).expect("the older ta reads it");
        let rewritten = serde_json::to_string_pretty(&older).expect("serialize") + "\n";
        f.write_raw(rewritten.as_bytes());
    }
    let before = f.file();
    for old in &issued {
        let err = f
            .update_at(id, old, Change::Hide, now)
            .expect_err("an earlier revision");
        assert_eq!(err.kind(), Some("stale_revision"), "{err}");
    }
    assert_eq!(f.file(), before);
}

/// #14120: a file written before the fix loads, is not rewritten by a read,
/// and stays revision-checked.
#[test]
fn a_list_without_the_new_field_loads_and_is_checked() {
    let f = fixture(&[]);
    let raw = r#"{
  "projects": [
    {
      "id": "prj_old",
      "title": "Old",
      "hidden": false,
      "roots": [],
      "assistants": [],
      "created_at": "2026-12-01T09:00:00Z",
      "updated_at": "2026-12-01T09:00:00Z"
    }
  ]
}
"#;
    f.write_raw(raw.as_bytes());
    let revision = json!(revision_of(raw));
    let want = json!({
        "id": "prj_old", "title": "Old", "hidden": false, "roots": [], "assistants": [],
        "revision": revision,
        "created_at": "2026-12-01T09:00:00Z", "updated_at": "2026-12-01T09:00:00Z",
    });
    assert_eq!(
        list_at(&f.path).expect("list"),
        json!({ "projects": [want] })
    );
    assert_eq!(get_at(&f.path, "prj_old").expect("get"), want);
    let id = json!("prj_old");
    let err = f
        .update(&id, &json!("stale"), Change::Hide)
        .expect_err("stale");
    assert_eq!(err.kind(), Some("stale_revision"), "{err}");
    assert_eq!(f.file(), raw, "a read and a refused write change nothing");
    let hidden = f.update(&id, &revision, Change::Hide).expect("hide");
    assert_eq!(hidden["revision"], revision_of(&f.file()));
    let err = f
        .update(&id, &revision, Change::Show)
        .expect_err("the old file's revision is spent");
    assert_eq!(err.kind(), Some("stale_revision"), "{err}");
}

/// Every verb on `f` fails, with no refusal kind and no answer.
fn assert_every_write_fails(f: &Fixture, revision: &Value) {
    let err = f.create("x", &[]).expect_err("create");
    assert_eq!(err.kind(), None, "{err}");
    let err = f
        .update(&json!("prj_1"), revision, Change::Hide)
        .expect_err("update");
    assert_eq!(err.kind(), None, "{err}");
}

#[test]
fn a_non_utf8_list_is_a_failure_and_is_kept() {
    let f = fixture(&[]);
    let bytes = b"{\"projects\": [\xff]}";
    f.write_raw(bytes);
    let err = list_at(&f.path).expect_err("not UTF-8");
    assert_eq!(err.kind(), None, "{err}");
    assert_every_write_fails(&f, &json!("any"));
    assert_eq!(std::fs::read(&f.path).expect("read"), bytes);
}

/// A directory at the file's path cannot be read as a file by any user, root
/// included, so the case needs no permission bits.
#[test]
fn an_unreadable_list_is_a_failure_and_writes_nothing() {
    let f = fixture(&[]);
    std::fs::create_dir_all(&f.path).expect("mkdir at the file's path");
    let err = list_at(&f.path).expect_err("unreadable");
    assert_eq!(err.kind(), None, "{err}");
    assert_every_write_fails(&f, &json!("any"));
    assert!(f.path.is_dir(), "the path is untouched");
}

/// A directory at `<file>.tmp` stops the writer before it publishes.
#[test]
fn a_failed_write_is_a_failure_and_keeps_the_list() {
    let f = fixture(&[]);
    let made = f.one();
    let before = f.file();
    let tmp = PathBuf::from(format!("{}.tmp", text(&f.path)));
    std::fs::create_dir(&tmp).expect("block the tmp file");
    let err = f.create("x", &[]).expect_err("create");
    assert_eq!(err.kind(), None, "{err}");
    let err = f
        .update(&made["id"], &made["revision"], Change::Hide)
        .expect_err("update");
    assert_eq!(err.kind(), None, "{err}");
    assert_eq!(f.file(), before, "a failed write keeps the list");
    assert_eq!(list_at(&f.path).expect("list"), json!({"projects": [made]}));
}

/// AC 4: `/`, the home directory and the temp directory are each `invalid`
/// (`400`), as are a relative path, a missing path and a file.
#[test]
fn bad_roots_are_invalid() {
    let f = fixture(&[]);
    let file = f.work.join("a/file.txt");
    std::fs::write(&file, "x").expect("write");
    let mut bad: Vec<String> = vec!["/".into(), text(&std::env::temp_dir())];
    // #14069: with no home directory (no `HOME`), only the home case is skipped.
    bad.extend(dirs::home_dir().map(|home| text(&home)));
    bad.extend([
        "relative/dir".into(),
        text(&f.work.join("gone")),
        text(&file),
    ]);
    let made = f.one();
    for raw in &bad {
        let err = f.create("x", &[Path::new(raw)]).expect_err(raw);
        assert_eq!(err.kind(), Some("invalid"), "create {raw}: {err}");
        let change = Change::AddRoot(raw.clone());
        let err = f
            .update(&made["id"], &made["revision"], change)
            .expect_err(raw);
        assert_eq!(err.kind(), Some("invalid"), "add-root {raw}: {err}");
    }
    assert_eq!(list_at(&f.path).expect("list")["projects"], json!([made]));
}

#[test]
fn add_root_stores_the_canonical_path() {
    let f = fixture(&[]);
    let made = f.one();
    let raw = format!("{}/a/../b/", text(&f.work));
    let added = f
        .update(&made["id"], &made["revision"], Change::AddRoot(raw.clone()))
        .expect("add-root");
    let b = text(&f.work.join("b"));
    assert_eq!(added["roots"], json!([text(&f.work.join("a")), b]));
    assert_ne!(added["revision"], made["revision"]);
    let removed = f
        .update(&made["id"], &added["revision"], Change::RemoveRoot(raw))
        .expect("remove-root by the same spelling");
    assert_eq!(removed["roots"], json!([text(&f.work.join("a"))]));
}

#[test]
fn a_duplicate_root_in_one_create_is_refused() {
    let f = fixture(&[]);
    let a = f.work.join("a");
    let err = f.create("x", &[&a, &a]).expect_err("duplicate");
    assert_eq!(err.kind(), Some("duplicate"), "{err}");
    assert!(!f.path.exists(), "a refused create writes nothing");
}

#[test]
fn a_duplicate_root_or_link_is_refused() {
    let f = fixture(&["izzie"]);
    let made = f.one();
    let a = text(&f.work.join("a"));
    let err = f
        .update(&made["id"], &made["revision"], Change::AddRoot(a))
        .expect_err("duplicate root");
    assert_eq!(err.kind(), Some("duplicate"), "{err}");
    let linked = f
        .update(&made["id"], &made["revision"], Change::Link("izzie".into()))
        .expect("link");
    let err = f
        .update(
            &made["id"],
            &linked["revision"],
            Change::Link("izzie".into()),
        )
        .expect_err("linked twice");
    assert_eq!(err.kind(), Some("duplicate"), "{err}");
}

/// AC 4: `link` needs a known instance, and it never touches the instance's
/// own `project_dir` setting (`config.toml`, #14063).
#[test]
fn link_needs_a_known_instance() {
    let f = fixture(&["izzie"]);
    let made = f.one();
    let err = f
        .update(&made["id"], &made["revision"], Change::Link("ghost".into()))
        .expect_err("unknown instance");
    assert_eq!(err.kind(), Some("not_found"), "{err}");
    let linked = f
        .update(&made["id"], &made["revision"], Change::Link("izzie".into()))
        .expect("link");
    assert_eq!(linked["assistants"], json!(["izzie"]));
    assert!(
        !f.root.join("izzie/config.toml").exists(),
        "link writes no project_dir"
    );
}

#[test]
fn removing_an_absent_root_or_assistant_is_not_found() {
    let f = fixture(&["izzie"]);
    let made = f.one();
    let b = text(&f.work.join("b"));
    for change in [Change::RemoveRoot(b), Change::Unlink("izzie".into())] {
        let err = f
            .update(&made["id"], &made["revision"], change)
            .expect_err("absent");
        assert_eq!(err.kind(), Some("not_found"), "{err}");
    }
}

#[test]
fn each_update_action_changes_only_its_field() {
    let f = fixture(&["izzie"]);
    let made = f.one();
    let b = text(&f.work.join("b"));
    let steps = [
        (
            Change::Rename("  Renamed  ".into()),
            "title",
            json!("Renamed"),
        ),
        (Change::Hide, "hidden", json!(true)),
        (Change::Show, "hidden", json!(false)),
        (Change::Link("izzie".into()), "assistants", json!(["izzie"])),
        (Change::Unlink("izzie".into()), "assistants", json!([])),
        (
            Change::AddRoot(b),
            "roots",
            json!([text(&f.work.join("a")), text(&f.work.join("b"))]),
        ),
    ];
    let mut last = made.clone();
    for (change, field, want) in steps {
        let next = f
            .update(&made["id"], &last["revision"], change)
            .expect(field);
        assert_eq!(next[field], want, "{field}");
        assert_eq!(next["id"], made["id"]);
        assert_eq!(next["created_at"], made["created_at"]);
        assert_eq!(next["revision"], revision_of(&f.file()));
        last = next;
    }
    let err = f
        .update(&made["id"], &last["revision"], Change::Rename(" ".into()))
        .expect_err("a blank title");
    assert_eq!(err.kind(), Some("invalid"), "{err}");
}

#[test]
fn the_cli_parses_every_action() {
    let parse = |words: &[&str]| {
        let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        Action::from_flags(&mut parse_flags(&words).expect("flags"))
    };
    let update = |change| Action::Update {
        id: "prj_1".into(),
        change,
    };
    let cases = [
        (
            vec!["--action", "rename", "--id", "prj_1", "--title", "T"],
            update(Change::Rename("T".into())),
        ),
        (
            vec!["--action", "hide", "--id", "prj_1"],
            update(Change::Hide),
        ),
        (
            vec!["--action", "show", "--id", "prj_1"],
            update(Change::Show),
        ),
        (
            vec!["--action", "add-root", "--id", "prj_1", "--path", "/p"],
            update(Change::AddRoot("/p".into())),
        ),
        (
            vec!["--action", "remove-root", "--id", "prj_1", "--path", "/p"],
            update(Change::RemoveRoot("/p".into())),
        ),
        (
            vec!["--action", "link", "--id", "prj_1", "--assistant", "izzie"],
            update(Change::Link("izzie".into())),
        ),
        (
            vec![
                "--action",
                "unlink",
                "--id",
                "prj_1",
                "--assistant",
                "izzie",
            ],
            update(Change::Unlink("izzie".into())),
        ),
        (
            vec![
                "--action",
                "create",
                "--title",
                "T",
                "--roots",
                r#"["/a","/b"]"#,
            ],
            Action::Create {
                title: "T".into(),
                roots: vec!["/a".into(), "/b".into()],
            },
        ),
    ];
    for (words, want) in cases {
        assert_eq!(parse(&words).expect("parses"), want, "{words:?}");
    }
    for (words, kind) in [
        (vec!["--action", "delete", "--id", "prj_1"], "invalid"),
        (vec!["--action", "hide"], "invalid"),
        (
            vec!["--action", "create", "--title", "T", "--roots", "/a"],
            "invalid",
        ),
    ] {
        let err = parse(&words).expect_err("refused");
        assert_eq!(err.kind(), Some(kind), "{words:?}: {err}");
    }
}
