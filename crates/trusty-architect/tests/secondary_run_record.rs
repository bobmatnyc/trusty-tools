//! #13886: the record of a separate run, made and changed through the library.
//!
//! Why: a record lets a run read files, so it exists only for one known sender,
//! once per request, and a closed one stays closed.
//! What: `create` and `advance` over an invented users directory.
//! Test: this file.

mod secondary_run_support;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use trusty_architect::secondary::run::{
    MAX_FILE, NewRun, Record, RunError, State, advance, create,
};

use secondary_run_support::{FACTS, FACTS_SHA, SESSION, World, at, chmod, mode, registry, user};

const ZZ: Option<&str> = Some("users/zz-1");
const FILES: &[(&str, &[u8])] = &[("facts.txt", FACTS.as_bytes())];

fn new_run<'a>(id: &'a str, run_dir: &'a Path) -> NewRun<'a> {
    NewRun {
        request_id: id,
        sender_id: ZZ,
        channel: "g",
        space: "sp",
        session_id: SESSION,
        seconds: 60,
        run_dir,
        files: FILES,
    }
}

fn made(w: &World, id: &str) -> Record {
    create(&w.users, &new_run(id, &w.work(id))).unwrap()
}

/// The users directory holds no record and no run folder `r1`.
#[track_caller]
fn nothing_made(w: &World, what: &str) {
    assert!(!w.state("r1").exists(), "{what}");
    assert!(!w.work("r1").exists(), "{what}");
}

fn refused(got: Result<Record, RunError>) -> String {
    match got {
        Err(RunError::Refused(code)) => code.to_owned(),
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn a_new_record_has_private_folders_and_files() {
    let w = World::new();
    std::fs::remove_dir(w.users.join("runs")).unwrap();
    let rec = made(&w, "r1");
    assert_eq!((rec.state, rec.user.as_str()), (State::Received, "zz"));
    assert_eq!(rec.files[0].sha256, FACTS_SHA);
    let dir = w.state("r1");
    for folder in [
        w.users.join("runs"),
        dir.clone(),
        dir.join("files"),
        w.work("r1"),
    ] {
        assert_eq!(mode(&folder), 0o700, "{folder:?}");
    }
    for file in ["run.json", "guard.jsonl", "files/facts.txt"] {
        assert_eq!(mode(&dir.join(file)), 0o600, "{file}");
    }
    advance(&w.users, "r1", State::Checking, "").unwrap();
    assert_eq!(mode(&dir.join("run.json")), 0o600);
    let text = std::fs::read_to_string(dir.join("run.json")).unwrap();
    let stored: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(stored["state"], "checking");
    assert_eq!(stored["source_dir"], json!(dir.join("files")));
}

#[test]
fn every_invalid_field_is_refused_and_leaves_nothing() {
    let w = World::new();
    let work = w.work("r1");
    let good = || new_run("r1", &work);
    let refuse = |m: NewRun<'_>, field: &str| {
        let got = create(&w.users, &m);
        assert!(
            matches!(&got, Err(RunError::Field(f)) if *f == field),
            "{field}: {got:?}"
        );
        nothing_made(&w, field);
    };
    let long = "a".repeat(65);
    for id in ["", "-a", "_a", "a.b", "a/b", "..", "a b", "a\n", "é", &long] {
        refuse(
            NewRun {
                request_id: id,
                ..good()
            },
            "request_id",
        );
    }
    for session_id in ["", "a b", "../x"] {
        refuse(
            NewRun {
                session_id,
                ..good()
            },
            "session_id",
        );
    }
    refuse(
        NewRun {
            channel: "g g",
            ..good()
        },
        "channel",
    );
    refuse(
        NewRun {
            space: "",
            ..good()
        },
        "space",
    );
    for seconds in [i64::MIN, -1, 0, 601, i64::MAX] {
        refuse(NewRun { seconds, ..good() }, "expires");
    }
    let large = vec![b'a'; usize::try_from(MAX_FILE).unwrap() + 1];
    let cases: [&[(&str, &[u8])]; 10] = [
        &[("", b"x")],
        &[(".", b"x")],
        &[("..", b"x")],
        &[("a/b", b"x")],
        &[("a\0b", b"x")],
        &[("a.txt", b"x"), ("A.txt", b"y")],
        &[("my-Secret.txt", b"x")],
        &[("credentials", b"x")],
        &[(".env", b"x")],
        &[("large", &large)],
    ];
    for files in cases {
        refuse(NewRun { files, ..good() }, "files");
    }
    let link = w.root.join("link");
    std::os::unix::fs::symlink(w.root.join("work"), &link).unwrap();
    std::fs::create_dir(w.work("there")).unwrap();
    let inside = w.users.join("runs/r1/files/run");
    for dir in [
        PathBuf::from("work/r1"),
        link.join("r1"),
        w.root.join("work/../work/r1"),
        w.root.join("work/./r1"),
        w.root.join("none/r1"),
        w.work("there"),
        w.users.join("r1"),
        inside,
        w.root.clone(),
    ] {
        refuse(
            NewRun {
                run_dir: &dir,
                ..good()
            },
            "run_dir",
        );
    }
    assert!(w.audit_rows().is_empty());
}

#[test]
fn a_request_id_is_used_once() {
    let w = World::new();
    made(&w, "r1");
    let before = std::fs::read(w.state("r1").join("run.json")).unwrap();
    let again = create(&w.users, &new_run("r1", &w.work("again")));
    assert!(matches!(again, Err(RunError::Repeated)), "{again:?}");
    assert!(!w.work("again").exists());
    assert_eq!(
        std::fs::read(w.state("r1").join("run.json")).unwrap(),
        before
    );
}

/// Why: a record for the wrong person would answer one user with another's files.
/// What: every sender case of the scratch proof, and a repeated name.
/// Test: this test.
#[test]
fn only_one_exact_sender_matches() {
    let zz = || user("zz", "users/zz-1", "sp");
    let second = |sender: &str, space: &str| user("second", sender, space);
    let edit = |mut u: Value, key: &str, v: Value| {
        u[key] = v;
        u
    };
    let two = vec![zz(), second("users/zz-2", "sp")];
    let one = vec![zz()];
    let cases = [
        ("known", one.clone(), ZZ, "g", "sp", Some("zz")),
        ("first of two", two.clone(), ZZ, "g", "sp", Some("zz")),
        (
            "second of two",
            two.clone(),
            Some("users/zz-2"),
            "g",
            "sp",
            Some("second"),
        ),
        ("stranger", two, Some("users/zz-9"), "g", "sp", None),
        ("other space", one.clone(), ZZ, "g", "sp9", None),
        ("other channel", one.clone(), ZZ, "mail", "sp", None),
        (
            "suspended",
            vec![edit(zz(), "status", json!("suspended"))],
            ZZ,
            "g",
            "sp",
            None,
        ),
        (
            "one id twice",
            vec![zz(), second("users/zz-1", "sp")],
            ZZ,
            "g",
            "sp",
            None,
        ),
        (
            "one id twice, two spaces",
            vec![zz(), second("users/zz-1", "sp2")],
            ZZ,
            "g",
            "sp",
            None,
        ),
        (
            "a suspended twin",
            vec![
                zz(),
                edit(second("users/zz-1", "sp"), "status", json!("suspended")),
            ],
            ZZ,
            "g",
            "sp",
            None,
        ),
    ];
    for (name, users, sender, channel, space, want) in cases {
        let w = World::new();
        w.put_registry(&registry(&users));
        let work = w.work("r1");
        let got = create(
            &w.users,
            &NewRun {
                sender_id: sender,
                channel,
                space,
                ..new_run("r1", &work)
            },
        );
        match want {
            Some(user) => assert_eq!(got.unwrap().user, user, "{name}"),
            None => {
                assert_eq!(refused(got), "sender", "{name}");
                nothing_made(&w, name);
            }
        }
    }
}

/// Why: the old commands keep the last entry of a repeated name, which would
/// hide the first one from the sender match.
/// What: a name in two entries is nobody, whichever of them has the id.
/// Test: this test.
#[test]
fn a_repeated_name_never_matches() {
    let with_id = || user("zz", "users/zz-1", "sp");
    let without = || user("zz", "users/zz-2", "sp");
    for users in [[with_id(), without()], [without(), with_id()]] {
        let w = World::new();
        w.put_registry(&registry(&users));
        let got = create(&w.users, &new_run("r1", &w.work("r1")));
        assert_eq!(refused(got), "sender");
    }
}

#[test]
fn a_malformed_message_id_never_matches() {
    let w = World::new();
    let work = w.work("r1");
    let long = format!("users/{}", "a".repeat(65));
    for bad in [
        "",
        "zz-1",
        "users/",
        "Users/zz-1",
        "users/ZZ-1",
        "users/zz-1 ",
        "users/zz-1\n",
        " users/zz-1",
        "users/zz-1/x",
        "users/../zz-1",
        &long,
    ] {
        let m = NewRun {
            sender_id: Some(bad),
            ..new_run("r1", &work)
        };
        assert_eq!(refused(create(&w.users, &m)), "sender", "{bad:?}");
    }
}

/// Why: one typo in one entry must not stop the other users, and an entry
/// without an id must not be everybody's.
/// What: a missing or malformed registry id never matches, also not a message
/// with none or with the same text; the other user still gets a record.
/// Test: this test.
#[test]
fn a_missing_or_malformed_registry_id_never_matches() {
    let mut entries = Vec::new();
    for id in [
        json!(null),
        json!(7),
        json!("zz-1"),
        json!("users/"),
        json!(""),
    ] {
        let mut e = user("zz", "", "sp");
        e["sender_id"] = id;
        entries.push(e);
    }
    let mut none = user("zz", "", "sp");
    none.as_object_mut().unwrap().remove("sender_id");
    entries.push(none);
    for entry in entries {
        let w = World::new();
        w.put_registry(&registry(&[entry.clone(), user("yy", "users/yy-1", "sp2")]));
        let work = w.work("r1");
        for sender_id in [None, entry["sender_id"].as_str()] {
            let m = NewRun {
                sender_id,
                ..new_run("r1", &work)
            };
            assert_eq!(refused(create(&w.users, &m)), "sender", "{entry}");
        }
        let m = NewRun {
            sender_id: Some("users/yy-1"),
            space: "sp2",
            ..new_run("r1", &work)
        };
        assert_eq!(create(&w.users, &m).unwrap().user, "yy", "{entry}");
    }
}

#[test]
fn a_suspended_user_gets_no_record() {
    let w = World::new();
    let flag = json!({"zz": at(-60)}).to_string();
    std::fs::write(w.users.join("burst.json"), flag).unwrap();
    let got = create(&w.users, &new_run("r1", &w.work("r1")));
    assert_eq!(refused(got), "suspended");
    nothing_made(&w, "suspended");
}

#[test]
fn a_disabled_registry_gives_no_record() {
    let w = World::new();
    let mut reg = registry(&[user("zz", "users/zz-1", "sp")]);
    reg["enabled"] = json!(false);
    w.put_registry(&reg);
    let got = create(&w.users, &new_run("r1", &w.work("r1")));
    assert_eq!(refused(got), "registry");
    nothing_made(&w, "disabled");
}

#[test]
fn a_request_and_a_refused_sender_leave_a_row_without_text() {
    let w = World::new();
    made(&w, "r1");
    let work = w.work("r2");
    // Five refusals must not suspend anyone.
    for _ in 0..5 {
        let m = NewRun {
            sender_id: Some("users/zz-9"),
            ..new_run("r2", &work)
        };
        assert_eq!(refused(create(&w.users, &m)), "sender");
    }
    let rows = w.audit_rows();
    assert_eq!(rows.len(), 6);
    for (row, want) in [
        (&rows[0], ["allow", "SU-18", "r1", "zz"]),
        (&rows[1], ["deny", "SU-18", "r2", ""]),
    ] {
        let got = ["decision", "rule", "request_id", "user"].map(|k| row[k].as_str().unwrap());
        assert_eq!(got, want);
        assert_eq!((&row["text"], &row["channel"]), (&json!(""), &json!("g")));
    }
    assert!(!w.users.join("burst.json").exists());
}

#[test]
fn a_request_row_that_cannot_be_written_leaves_nothing() {
    let w = World::new();
    std::fs::create_dir(w.users.join("audit.jsonl")).unwrap();
    let got = create(&w.users, &new_run("r1", &w.work("r1")));
    assert!(matches!(got, Err(RunError::Fault(_))), "{got:?}");
    nothing_made(&w, "no row");
}

#[test]
fn only_the_planned_changes_of_state_are_possible() {
    use State::{Cancelled, Checking, Held, Received, Refused, Running, Sent, Timeout};
    let all = [
        Received, Checking, Running, Sent, Held, Timeout, Cancelled, Refused,
    ];
    let planned = [
        (Received, Checking),
        (Received, Refused),
        (Checking, Running),
        (Checking, Held),
        (Running, Sent),
        (Running, Held),
        (Running, Timeout),
        (Running, Cancelled),
    ];
    let w = World::new();
    made(&w, "r1");
    let file = w.state("r1").join("run.json");
    let stored = std::fs::read_to_string(&file).unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    for from in all {
        for to in all {
            let mut rec = stored.clone();
            rec["state"] = json!(from);
            w.put_record("r1", &rec);
            let before = std::fs::read(&file).unwrap();
            let got = advance(&w.users, "r1", to, "a reason");
            if planned.contains(&(from, to)) {
                let rec = got.unwrap();
                assert_eq!((rec.state, rec.why.len()), (to, 1), "{from} to {to}");
            } else {
                assert!(
                    matches!(got, Err(RunError::Transition { .. })),
                    "{from} to {to}: {got:?}"
                );
                assert_eq!(std::fs::read(&file).unwrap(), before, "{from} to {to}");
            }
        }
    }
}

#[test]
fn an_open_record_folder_is_refused() {
    let w = World::new();
    chmod(&w.users.join("runs"), 0o755);
    let got = create(&w.users, &new_run("r1", &w.work("r1")));
    assert!(
        matches!(got, Err(RunError::Field("record folder"))),
        "{got:?}"
    );
    nothing_made(&w, "open folder");
}
