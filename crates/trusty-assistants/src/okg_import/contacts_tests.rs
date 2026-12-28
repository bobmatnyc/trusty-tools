//! Tests of `ta okg import-contacts`. Every name, address and number is
//! invented; no address book is read. #14462

use std::path::PathBuf;

use chrono::TimeZone;

use super::*;

const TABLE: &str = "[okg.contacts]\nsource = \"apple\"\n";

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 15, hour, 0, 0).unwrap()
}

struct Root(tempfile::TempDir);

impl Root {
    /// A root with these assistants, each by name and config.
    fn new(homes: &[(&str, &str)]) -> Root {
        let root = Root(tempfile::tempdir().unwrap());
        for (name, config) in homes {
            let home = root.path().join(name);
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("config.toml"), config).unwrap();
        }
        root
    }

    fn path(&self) -> PathBuf {
        self.0.path().canonicalize().unwrap()
    }

    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        walkdir::WalkDir::new(self.path())
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| (e.path().to_path_buf(), std::fs::read(e.path()).unwrap()))
            .collect()
    }

    fn ask(&self, verb: Verb, body: &Value, hour: u32) -> Result<Value, ContactsError> {
        answer(&self.path(), verb, body.to_string().as_bytes(), at(hour))
    }

    fn preview(&self, contacts: &Value) -> Value {
        let body = json!({ "contacts": contacts });
        self.ask(Verb::Preview, &body, 1).unwrap()
    }

    fn apply(&self, contacts: &Value, hour: u32) -> Value {
        let body = json!({
            "contacts": contacts,
            "accept": self.preview(contacts)["accept"],
        });
        self.ask(Verb::Apply, &body, hour).unwrap()
    }
}

fn book() -> Value {
    json!([
        {
            "id": "C1:Person", "name": " \"Sample  One\" ", "addresses": ["one@example.org"],
            "phones": ["+1 555 0100"], "organization": "Sample\nBoats", "title": "Builder",
        },
        { "id": "C2:Person", "name": "Sample Two", "addresses": ["two@example.org"] },
        { "id": "C3:Person", "organization": "Sample Boats", "phones": ["555 0103"] },
    ])
}

/// No answer and no error may hold a word of the book.
fn assert_no_contact(said: &str) {
    for word in [
        "Sample", "sample", "example", "555 0", "+1555", "Boats", "Builder", ":Person",
    ] {
        assert!(!said.contains(word), "{word:?} in {said}");
    }
}

#[test]
fn a_preview_counts_and_an_apply_does_what_it_showed() {
    let root = Root::new(&[("one", TABLE)]);
    let before = root.files();
    let shown = root.preview(&book());
    assert_eq!(root.files(), before);
    let seal = shown["accept"].clone();
    let want = |dry: bool, run: &Value| {
        json!({
            "version": 1, "assistant": "one", "dry_run": dry, "contacts": 3,
            "new": 2, "changed": 0, "unchanged": 0, "named": 0,
            "left": { "no name": 1 }, "values_left": 0, "gone": 0,
            "accept": seal, "run": run, "last_run": run,
        })
    };
    assert_eq!(shown, want(true, &Value::Null));
    let did = root.apply(&book(), 2);
    let run = did["run"].clone();
    assert!(run.as_str().unwrap().starts_with("contacts-"));
    assert_eq!(did, want(false, &run));
    let id = format!(
        "one/okg/people/sample-one-{}.md",
        &sha256("one@example.org")[..8]
    );
    let text = std::fs::read_to_string(root.path().join(id)).unwrap();
    for line in [
        "title: Sample One\n",
        "organization: Sample Boats\n",
        "job_title: Builder\n",
    ] {
        assert!(text.contains(line), "{line}");
    }
    // The same list again: nothing to do, and nothing done.
    let before = root.files();
    let again = root.apply(&book(), 3);
    assert_eq!(
        (&again["unchanged"], &again["run"]),
        (&json!(2), &Value::Null)
    );
    assert_eq!(again["last_run"], run);
    assert_eq!(root.files(), before);
    for said in [shown, did, again] {
        assert_no_contact(&said.to_string());
    }
}

#[test]
fn an_apply_without_a_fresh_preview_writes_nothing() {
    let root = Root::new(&[("one", TABLE)]);
    let before = root.files();
    let seal = root.preview(&book())["accept"].clone();
    let mut other = book();
    other[1]["phones"] = json!(["555 0102"]);
    for (contacts, accept) in [
        (&other, &seal),
        (&book(), &json!("")),
        (&book(), &json!("0")),
    ] {
        let body = json!({ "contacts": contacts, "accept": accept });
        let e = root.ask(Verb::Apply, &body, 2).unwrap_err();
        assert!(matches!(e, ContactsError::Changed) && e.is_refusal());
    }
    let body = json!({ "contacts": book() });
    let e = root.ask(Verb::Apply, &body, 2).unwrap_err();
    assert!(matches!(e, ContactsError::Body));
    assert_eq!(root.files(), before);
    // Nor when the tree has changed since.
    root.apply(&other, 3);
    let body = json!({ "contacts": book(), "accept": seal });
    let e = root.ask(Verb::Apply, &body, 4).unwrap_err();
    assert!(matches!(e, ContactsError::Changed));
}

#[test]
fn an_undo_takes_a_run_back() {
    let root = Root::new(&[("one", TABLE)]);
    let gone = |name: &str| root.ask(Verb::Undo, &json!({ "run": name }), 5);
    let e = gone("contacts-0-0").unwrap_err();
    assert!(matches!(e, ContactsError::NoSuchRun));
    assert!(!root.path().join("one/okg").exists());
    let run = root.apply(&book(), 2)["run"].clone();
    let done = gone(run.as_str().unwrap()).unwrap();
    let want = json!({
        "version": 1, "assistant": "one",
        "removed": 2, "restored": 0, "already": 0, "left": 0,
    });
    assert_eq!(done, want);
    assert_eq!(root.preview(&book())["new"], 2);
    for name in ["", "contacts-0-0", "../revisions", "documents-0-0"] {
        let e = gone(name).unwrap_err();
        assert!(matches!(e, ContactsError::NoSuchRun), "{name}");
    }
}

#[test]
fn the_state_names_the_assistant_and_its_last_run() {
    let root = Root::new(&[("one", TABLE)]);
    let state = || answer(&root.path(), Verb::State, b"", at(4)).unwrap();
    let want = |run: &Value| json!({ "version": 1, "assistant": "one", "last_run": run });
    let before = root.files();
    assert_eq!(state(), want(&Value::Null));
    assert_eq!(root.files(), before);
    let run = root.apply(&book(), 2)["run"].clone();
    assert_eq!(state(), want(&run));
    let e = answer(&root.path(), Verb::State, b"{}", at(4)).unwrap_err();
    assert!(matches!(e, ContactsError::Body));
    // The same homes are refused as for the others.
    let root = Root::new(&[(NEVER, TABLE)]);
    let e = answer(&root.path(), Verb::State, b"", at(4)).unwrap_err();
    assert!(matches!(e, ContactsError::NotAllowed));
}

#[test]
fn an_empty_list_is_refused_and_nobody_is_gone() {
    let root = Root::new(&[("one", TABLE)]);
    root.apply(&book(), 2);
    let before = root.files();
    for verb in [Verb::Preview, Verb::Apply] {
        let mut body = json!({ "contacts": [] });
        if verb == Verb::Apply {
            body["accept"] = json!("0");
        }
        let e = root.ask(verb, &body, 3).unwrap_err();
        assert!(matches!(e, ContactsError::Empty) && e.is_refusal());
    }
    assert_eq!(root.files(), before);
}

#[test]
fn a_body_of_another_form_is_refused_without_quoting_it() {
    let root = Root::new(&[("one", TABLE)]);
    let before = root.files();
    let with = |key: &str, value: Value| {
        let mut all = book();
        all[0][key] = value;
        json!({ "contacts": all })
    };
    let mut bodies = vec![
        json!({}),
        json!([]),
        json!({ "contacts": book(), "assistant": "one" }),
        with("id", json!("")),
        with("id", json!("Sample One")),
        with("id", json!("C2:Person")),
        with("phones", json!("555 0100")),
        with("name", json!("Sample ".repeat(29))),
        with("addresses", json!(vec!["one@example.org"; 51])),
        with("phones", json!(["5".repeat(321)])),
    ];
    // What Contacts also holds can neither come in nor stay.
    for key in [
        "note",
        "notes",
        "birthday",
        "picture",
        "image",
        "postal",
        "urls",
        "relations",
    ] {
        bodies.push(with(key, json!("Sample")));
    }
    for body in &bodies {
        let e = root.ask(Verb::Preview, body, 1).unwrap_err();
        assert!(matches!(e, ContactsError::Body), "{e}");
        assert!(e.to_string().starts_with("invalid: "));
        assert_no_contact(&e.to_string());
    }
    let many: Vec<Value> = (0..=MAX_CONTACTS)
        .map(|n| json!({ "id": n.to_string() }))
        .collect();
    for body in [
        json!({ "contacts": many }).to_string(),
        " ".repeat(MAX_BODY + 1),
    ] {
        let e = answer(&root.path(), Verb::Preview, body.as_bytes(), at(1)).unwrap_err();
        assert!(matches!(e, ContactsError::Body));
    }
    assert_eq!(root.files(), before);
}

#[test]
fn only_a_home_that_says_so_takes_the_contacts() {
    let refused = |homes: &[(&str, &str)]| {
        let root = Root::new(homes);
        let before = root.files();
        let body = json!({ "contacts": book() });
        let e = root.ask(Verb::Preview, &body, 1).unwrap_err();
        assert!(e.is_refusal(), "{e}");
        let e2 = root.ask(Verb::Undo, &json!({ "run": "contacts-0-0" }), 1);
        assert_eq!(e2.unwrap_err().to_string(), e.to_string());
        assert_eq!(root.files(), before);
        assert_no_contact(&e.to_string());
        e
    };
    let e = refused(&[("one", ""), ("two", "[okg.import]\n")]);
    assert!(matches!(e, ContactsError::NotSet));
    let e = refused(&[("one", TABLE), ("two", TABLE)]);
    assert!(matches!(e, ContactsError::Taken(_)));
    for odd in ["[okg.contacts]\n", "[okg.contacts]\nsource = \"google\"\n"] {
        let e = refused(&[("one", odd)]);
        assert!(matches!(e, ContactsError::Settings(name) if name == "one"));
    }
    // One that cannot be read is not skipped.
    let e = refused(&[("one", TABLE), ("two", "[okg\n")]);
    assert!(matches!(e, ContactsError::Unchecked(name) if name == "two"));
    // The setting moved, and the contacts stand in the first tree.
    let root = Root::new(&[("one", TABLE), ("two", "")]);
    root.apply(&book(), 2);
    std::fs::write(root.path().join("one/config.toml"), "").unwrap();
    std::fs::write(root.path().join("two/config.toml"), TABLE).unwrap();
    let e = root.ask(Verb::Preview, &json!({ "contacts": book() }), 3);
    assert!(matches!(e, Err(ContactsError::Taken(name)) if name == "one"));
}

#[test]
fn the_cto_assistant_never_takes_the_contacts() {
    let body = json!({ "contacts": book() });
    for homes in [
        vec![(NEVER, TABLE)],
        vec![(NEVER, TABLE), ("one", TABLE)],
        vec![(NEVER, "[okg.contacts]\n"), ("one", TABLE)],
    ] {
        let root = Root::new(&homes);
        let e = root.ask(Verb::Preview, &body, 1).unwrap_err();
        assert!(e.to_string().starts_with("not_"), "{e}");
        assert!(!root.path().join(NEVER).join("okg").exists());
    }
    let root = Root::new(&[(NEVER, TABLE)]);
    let e = root.ask(Verb::Preview, &body, 1).unwrap_err();
    assert!(matches!(e, ContactsError::NotAllowed) && e.is_refusal());
    // Beside one that is set, it is only not in the way.
    let root = Root::new(&[(NEVER, ""), ("one", TABLE)]);
    assert_eq!(root.preview(&book())["assistant"], "one");
}

#[test]
fn the_owners_own_card_is_left() {
    let import = "[okg.import]\naccount = \"home\"\nmailbox = \"Two@example.org\"\n";
    let root = Root::new(&[("one", &format!("{TABLE}{import}"))]);
    let mut all = book();
    all[1]["addresses"] = json!(["two+boats@example.org"]);
    let shown = root.preview(&all);
    assert_eq!(shown["new"], 1);
    assert_eq!(shown["left"], json!({ "no name": 1, OWN_CARD: 1 }));
}
