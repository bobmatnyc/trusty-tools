//! Tests of the `ta okg` read verbs over two invented trees (#14392).
//!
//! `alpha` and `beta` share titles, ids and link targets on purpose, so a
//! read that crossed from one tree into the other would show.

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::cli::{Common, ReadVerb, render};
use super::links::{Direction, LinkState, Neighbour};
use super::page::{MAX_LIMIT, Page};
use super::query::Field;
use super::{Answer, Entry, Okg, OkgReadError};

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const ALPHA: &[(&str, &str)] = &[
    (
        "people/jose.md",
        "---\ntype: Person\ntitle: José Ångström\nknows: \"[[Bob]]\"\n\
         works_at: [\"[[Acme]]\", \"[[Acme]]\"]\nmember_of: \"[[Zenith Club]]\"\n---\n",
    ),
    ("people/bob-1.md", "---\ntype: Person\ntitle: Bob\n---\n"),
    ("people/bob-2.md", "---\ntype: Person\ntitle: Bob\n---\n"),
    ("orgs/acme.md", "---\ntype: Org\ntitle: Acme\n---\n"),
    (
        "notes/plan.md",
        "---\ntype: Note\ntitle: The Harbour Plan\nabout: \"[[José Ångström]]\"\n\
         source_id: docs\nsource_kind: docstore\nsource_item_id: plan.txt\n\
         source_timestamp: \"2026-01-02T03:04:05Z\"\ntrust: internal\n\
         sources:\n  - resource: file:plan.txt\n  - old/plan.txt\n---\n\
         First the crane.\nThen the Café\nneeds a new roof before winter.\n",
    ),
    ("notes/half.md", "---\ntype: Note\ntitle: Half wr"),
];

const BETA: &[(&str, &str)] = &[
    (
        "people/jose.md",
        "---\ntype: Person\ntitle: José Ångström\nknows: \"[[Acme]]\"\n---\nBETAONLY\n",
    ),
    (
        "orgs/acme.md",
        "---\ntype: Org\ntitle: Acme\n---\nBETAONLY\n",
    ),
    (
        "orgs/zenith.md",
        "---\ntype: Betatype\ntitle: Zenith Club\nhosts: \"[[Acme]]\"\n---\nBETAONLY\n",
    ),
    (
        "notes/plan.md",
        "---\ntype: Note\ntitle: The Harbour Plan\nabout: \"[[Acme]]\"\n---\nBETAONLY crane\n",
    ),
];

/// An assistants root with `alpha` and `beta`, and links in `alpha` to
/// `beta`'s file and folder.
fn two_trees() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for (name, files) in [("alpha", ALPHA), ("beta", BETA)] {
        for (rel, text) in files {
            write(&root.path().join(name).join("okg"), rel, text);
        }
    }
    let (alpha, beta) = (root.path().join("alpha/okg"), root.path().join("beta/okg"));
    link(&beta.join("orgs/zenith.md"), &alpha.join("orgs/zenith.md"));
    link(&beta.join("orgs"), &alpha.join("shared"));
    root
}

fn link(to: &Path, at: &Path) {
    std::os::unix::fs::symlink(to, at).unwrap();
}

fn open(root: &TempDir, name: &str) -> Okg {
    Okg::open(root.path(), name).unwrap()
}

fn all() -> Page {
    page(MAX_LIMIT, None)
}

fn page(limit: usize, cursor: Option<&str>) -> Page {
    Page {
        limit,
        cursor: cursor.map(str::to_string),
    }
}

fn ids(answer: &Answer<Entry>) -> Vec<&str> {
    answer.items.iter().map(|e| e.id.as_str()).collect()
}

fn text_of<T: Serialize>(answer: Result<Answer<T>, OkgReadError>) -> String {
    serde_json::to_string(&answer.unwrap()).unwrap()
}

/// Why (#14392): isolation is the point of the command. No answer of one
/// assistant may hold a title, count, hit, suggestion or edge of another.
/// What: every query over `alpha`, whose tree holds links into `beta`.
/// Test: itself.
#[test]
fn no_answer_shows_the_other_tree() {
    let root = two_trees();
    let okg = open(&root, "alpha");
    let mut answers = vec![
        text_of(okg.types(&all())),
        text_of(okg.list(None, &all())),
        text_of(okg.suggest("the", &all())),
        text_of(okg.search("crane", &all())),
    ];
    for id in ["orgs/acme", "people/jose", "notes/plan"] {
        answers.push(text_of(okg.neighbours(id, &all())));
    }
    for answer in &answers {
        for foreign in ["BETAONLY", "Betatype", "orgs/zenith", "shared/", "beta"] {
            assert!(!answer.contains(foreign), "{foreign} in {answer}");
        }
    }
    for only_beta in ["zenith", "betaonly"] {
        assert_eq!(okg.suggest(only_beta, &all()).unwrap().total, 0);
        assert_eq!(okg.search(only_beta, &all()).unwrap().total, 0);
    }
    // Three people, one organisation, one note: nothing counted from `beta`.
    assert_eq!(okg.list(None, &all()).unwrap().total, 5);
    assert_eq!(open(&root, "beta").list(None, &all()).unwrap().total, 4);
}

/// Why (#14392): a title only another assistant holds must not resolve.
/// Test: itself.
#[test]
fn a_link_to_the_other_tree_stays_unresolved() {
    let root = two_trees();
    let answer = open(&root, "alpha").neighbours("people/jose", &all());
    let items = answer.unwrap().items;
    let club: Vec<&Neighbour> = items.iter().filter(|n| n.label == "member_of").collect();
    assert_eq!(club.len(), 1);
    assert_eq!(club[0].state, LinkState::Unresolved);
    assert_eq!(club[0].link, "Zenith Club");
    assert!(club[0].entry.is_none() && club[0].candidates.is_empty());
}

/// Why (#14392): the instance name is the one input that picks a folder.
/// What: unsafe names and an unknown one; no message names another instance.
/// Test: itself.
#[test]
fn an_unknown_or_unsafe_instance_is_refused() {
    let root = two_trees();
    let absolute = root.path().join("beta").display().to_string();
    for name in ["..", ".", "", "alpha/../beta", absolute.as_str(), "a\\b"] {
        let error = Okg::open(root.path(), name).unwrap_err();
        assert!(matches!(error, OkgReadError::InvalidInstance(_)), "{name}");
        assert!(error.is_refusal());
    }
    let error = Okg::open(root.path(), "gamma").unwrap_err();
    assert!(matches!(error, OkgReadError::UnknownInstance(_)));
    let text = error.to_string();
    assert!(!text.contains("alpha") && !text.contains("beta"), "{text}");
}

/// Why (#14392): a linked home or okg folder is another assistant's tree.
/// Test: itself.
#[test]
fn a_home_or_tree_that_is_a_link_is_refused() {
    let root = two_trees();
    link(&root.path().join("beta"), &root.path().join("linked-home"));
    std::fs::create_dir(root.path().join("linked-okg")).unwrap();
    link(
        &root.path().join("beta/okg"),
        &root.path().join("linked-okg/okg"),
    );
    for name in ["linked-home", "linked-okg"] {
        let error = Okg::open(root.path(), name).unwrap_err();
        assert!(matches!(error, OkgReadError::NotOwnTree(_)), "{name}");
        assert!(!error.to_string().contains("beta"), "{error}");
    }
}

/// Why (#14392): an entry id is input too, and must stay inside the tree.
/// What: ids that leave it are invalid; one only `beta` holds is unknown.
/// Test: itself.
#[test]
fn an_id_outside_the_tree_is_refused() {
    let root = two_trees();
    let okg = open(&root, "alpha");
    for id in [
        "../beta/okg/orgs/zenith",
        "/etc/hosts",
        "people/../orgs",
        "",
    ] {
        let error = okg.neighbours(id, &all()).unwrap_err();
        assert!(matches!(error, OkgReadError::InvalidId(_)), "{id}");
    }
    let error = okg.neighbours("orgs/zenith", &all()).unwrap_err();
    assert!(matches!(error, OkgReadError::UnknownEntry(_)));
}

/// Why (#14392): a file left out must be counted, in every answer.
/// What: one half-written file and two links in `alpha`; none in `beta`.
/// Test: itself.
#[test]
fn skipped_files_are_counted_in_the_answer() {
    let root = two_trees();
    let answer = serde_json::to_value(open(&root, "alpha").types(&all()).unwrap()).unwrap();
    assert_eq!(
        answer["skipped"],
        json!({"total": 3, "reasons": {"damaged": 1, "link": 2}})
    );
    let beta = open(&root, "beta").types(&all()).unwrap();
    assert_eq!(beta.skipped.total, 0);
}

/// Why (#14392): browsing starts from the types, then lists one of them.
/// Test: itself.
#[test]
fn types_count_and_list_filters() {
    let root = two_trees();
    let okg = open(&root, "alpha");
    let types = serde_json::to_value(okg.types(&all()).unwrap().items).unwrap();
    let want = json!([
        {"type": "Note", "count": 1}, {"type": "Org", "count": 1}, {"type": "Person", "count": 3}
    ]);
    assert_eq!(types, want);
    // Two entries titled Bob stay two entries, ordered by id.
    let people = okg.list(Some("Person"), &all()).unwrap();
    let want = ["people/bob-1", "people/bob-2", "people/jose"];
    assert_eq!(ids(&people), want);
    let every = okg.list(None, &all()).unwrap();
    let want = [
        "orgs/acme",
        "people/bob-1",
        "people/bob-2",
        "people/jose",
        "notes/plan",
    ];
    assert_eq!(ids(&every), want);
}

/// Why (#14392): a home without an ingest yet is an empty tree, not an error.
/// Test: itself.
#[test]
fn a_home_without_a_tree_is_empty() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("empty")).unwrap();
    let answer = open(&root, "empty").list(None, &all()).unwrap();
    assert_eq!((answer.total, answer.next_cursor), (0, None));
}

/// Why (#14392): the owner types without accents, and any title word counts.
/// Test: itself.
#[test]
fn suggest_matches_any_title_word_without_accents() {
    let root = two_trees();
    let extra = root.path().join("alpha/okg");
    write(
        &extra,
        "notes/z.md",
        "---\ntype: Note\ntitle: Old plan\n---\n",
    );
    write(
        &extra,
        "notes/y.md",
        "---\ntype: Note\ntitle: Plan Z\n---\n",
    );
    let okg = open(&root, "alpha");
    let suggest = |text: &str| {
        let answer = okg.suggest(text, &all()).unwrap();
        ids(&answer).join(" ")
    };
    assert_eq!(suggest("angs"), "people/jose");
    assert_eq!(suggest("JOSE"), "people/jose");
    assert_eq!(suggest("jos\u{e9} \u{e5}"), "people/jose");
    // Not in the middle of a word.
    assert_eq!(suggest("strom"), "");
    // A title that starts with the text comes first.
    assert_eq!(suggest("plan"), "notes/y notes/z notes/plan");
    let error = okg.suggest(" - ", &all()).unwrap_err();
    assert!(matches!(error, OkgReadError::EmptyQuery));
}

/// Why (#14392): a hit without its context does not tell the owner anything.
/// Test: itself.
#[test]
fn search_shows_the_passage_around_the_hit() {
    let root = two_trees();
    let okg = open(&root, "alpha");
    let answer = okg.search("cafe roof", &all()).unwrap();
    assert_eq!(answer.total, 1);
    assert_eq!(answer.items[0].entry.id, "notes/plan");
    let passage = answer.items[0].passage.as_ref().unwrap();
    assert_eq!(passage.field, Field::Body);
    assert_eq!(passage.before, "First the crane. Then the ");
    assert_eq!(passage.hit, "Café");
    assert_eq!(passage.after, " needs a new roof before winter.");
}

/// Why (#14392): the page marks the hit, so the hit must be the file's own
/// letters, accents written as separate marks included.
/// Test: itself.
#[test]
fn a_passage_keeps_the_text_as_written() {
    let root = two_trees();
    let body = "---\ntype: Note\n---\nEin Stra\u{df}en-Cafe\u{301}, gut.\n";
    write(&root.path().join("alpha/okg"), "notes/de.md", body);
    let okg = open(&root, "alpha");
    let hit = |text: &str| {
        let answer = okg.search(text, &all()).unwrap();
        let found = answer.items.into_iter().find(|h| h.entry.id == "notes/de");
        let passage = found.unwrap().passage.unwrap();
        (passage.hit, passage.after)
    };
    let after = "en-Cafe\u{301}, gut.".to_string();
    assert_eq!(hit("strass"), ("Stra\u{df}".to_string(), after));
    let after = ", gut.".to_string();
    assert_eq!(hit("cafe"), ("Cafe\u{301}".to_string(), after));
}

/// Why (#14392): every word must be found, and a title match comes first.
/// Test: itself.
#[test]
fn search_needs_every_word() {
    let root = two_trees();
    let extra = root.path().join("alpha/okg");
    let text = "---\ntype: Note\ntitle: A crane\n---\nharbour\n";
    write(&extra, "notes/a.md", text);
    let text = "---\ntype: Note\ntitle: Zebra crane harbour\n---\n";
    write(&extra, "notes/zebra.md", text);
    let okg = open(&root, "alpha");
    let found = |text: &str| {
        let items = okg.search(text, &all()).unwrap().items;
        let ids: Vec<String> = items.into_iter().map(|h| h.entry.id).collect();
        ids.join(" ")
    };
    assert_eq!(found("crane harbour"), "notes/zebra notes/a notes/plan");
    assert_eq!(found("crane submarine"), "");
}

/// Why (#14392): a relation is worth showing from both ends, with its label.
/// Test: itself.
#[test]
fn neighbours_run_both_ways_with_labels() {
    let root = two_trees();
    let answer = open(&root, "alpha").neighbours("people/jose", &all());
    let answer = answer.unwrap();
    assert_eq!(answer.entry.unwrap().id, "people/jose");
    let seen: Vec<_> = answer
        .items
        .iter()
        .map(|n| {
            let other = n.entry.as_ref().map(|e| e.id.as_str());
            (n.direction, n.label.as_str(), n.state, other)
        })
        .collect();
    let want = [
        (Direction::Out, "knows", LinkState::Ambiguous, None),
        (Direction::Out, "member_of", LinkState::Unresolved, None),
        // The file names Acme twice under one label: one relation.
        (
            Direction::Out,
            "works_at",
            LinkState::Resolved,
            Some("orgs/acme"),
        ),
        (
            Direction::In,
            "about",
            LinkState::Resolved,
            Some("notes/plan"),
        ),
    ];
    assert_eq!(seen, want);
}

/// Why (#14392): two entries share a title; a link to it must not pick one.
/// What: the outgoing side lists both, and each of them shows the incoming
/// link as ambiguous.
/// Test: itself.
#[test]
fn a_link_with_two_fits_is_ambiguous() {
    let root = two_trees();
    let okg = open(&root, "alpha");
    let both = ["people/bob-1", "people/bob-2"];
    for (id, direction) in [
        ("people/jose", Direction::Out),
        (both[0], Direction::In),
        (both[1], Direction::In),
    ] {
        let items = okg.neighbours(id, &all()).unwrap().items;
        let link = items.iter().find(|n| n.label == "knows").unwrap();
        assert_eq!(
            (link.direction, link.state),
            (direction, LinkState::Ambiguous)
        );
        let fits: Vec<&str> = link.candidates.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(fits, both);
    }
}

/// Why (#14392): the page must lead back to the original.
/// Test: itself.
#[test]
fn an_entry_names_its_sources() {
    let root = two_trees();
    let answer = open(&root, "alpha").list(Some("Note"), &all()).unwrap();
    assert_eq!(
        serde_json::to_value(&answer.items).unwrap(),
        json!([{
            "id": "notes/plan",
            "title": "The Harbour Plan",
            "type": "Note",
            "sources": [
                {
                    "source_id": "docs",
                    "kind": "docstore",
                    "item_id": "plan.txt",
                    "timestamp": "2026-01-02T03:04:05Z",
                    "trust": "internal"
                },
                {"resource": "file:plan.txt"},
                {"resource": "old/plan.txt"}
            ]
        }])
    );
}

/// Why (#14392): paging must show each item once, in one order, and the same
/// request must give the same bytes.
/// Test: itself.
#[test]
fn pages_cover_every_item_once_in_one_order() {
    let root = two_trees();
    let whole = open(&root, "alpha").list(None, &all()).unwrap();
    assert_eq!(whole.next_cursor, None);
    let (mut seen, mut cursor) = (Vec::new(), None);
    for _ in 0..3 {
        let at = page(2, cursor.as_deref());
        let part = open(&root, "alpha").list(None, &at).unwrap();
        assert_eq!((part.total, part.limit), (5, 2));
        seen.extend(part.items);
        cursor = part.next_cursor;
    }
    assert_eq!((seen, cursor), (whole.items, None));
    let over = page(MAX_LIMIT + 1, None);
    let over = open(&root, "alpha").list(None, &over).unwrap();
    assert_eq!(over.limit, MAX_LIMIT);
    let once = || text_of(open(&root, "alpha").neighbours("people/jose", &all()));
    assert_eq!(once(), once());
}

/// Why (#14392): a cursor of another assistant, another request or an older
/// tree must not silently show the wrong page.
/// Test: itself.
#[test]
fn a_foreign_or_stale_cursor_is_refused() {
    let root = two_trees();
    let okg = open(&root, "alpha");
    let first = okg.list(None, &page(1, None)).unwrap();
    let cursor = first.next_cursor.unwrap();
    let next = page(1, Some(&cursor));
    assert!(okg.list(None, &next).is_ok());
    let refused = |answer: Result<Answer<Entry>, OkgReadError>| {
        assert!(matches!(answer, Err(OkgReadError::StaleCursor)));
    };
    refused(open(&root, "beta").list(None, &next));
    refused(okg.list(Some("Org"), &next));
    for bad in ["", "0.x", "9.x", "x"] {
        refused(okg.list(None, &page(1, Some(bad))));
    }
    let text = "---\ntype: Org\ntitle: Aardvark\n---\n";
    write(&root.path().join("alpha/okg"), "orgs/aardvark.md", text);
    refused(open(&root, "alpha").list(None, &next));
}

/// Why (#14392): a title comes from mail and shared files; printed raw it
/// could move the terminal's cursor or hide text.
/// Test: itself.
#[test]
fn text_output_is_inert() {
    let root = two_trees();
    let text = "---\ntype: Trap\ntitle: \"a\\e[2Jb\\u202Ec\"\n---\n";
    write(&root.path().join("alpha/okg"), "notes/trap.md", text);
    let verb = ReadVerb::List {
        common: Common {
            instance: "alpha".to_string(),
            json: false,
            limit: None,
            cursor: None,
        },
        kind: Some("Trap".to_string()),
    };
    let out = render(root.path(), &verb).unwrap();
    let want = "a [2Jbc  [Trap]  notes/trap\n1 of 1\nnot shown: 3 (damaged 1, link 2)\n";
    assert_eq!(out, want);
}

/// Why (#14392): `--json` at a terminal is printed raw too.
/// What: a C1 control, a bidi mark and a tag character are escapes in the
/// output and unchanged once parsed.
/// Test: itself.
#[test]
fn json_output_is_inert() {
    let root = two_trees();
    let text = "---\ntype: Trap\ntitle: \"a\\u009B2Jb\\u202Ec\u{e0041}\"\n---\n";
    write(&root.path().join("alpha/okg"), "notes/trap.md", text);
    let verb = ReadVerb::List {
        common: Common {
            instance: "alpha".to_string(),
            json: true,
            limit: None,
            cursor: None,
        },
        kind: Some("Trap".to_string()),
    };
    let out = render(root.path(), &verb).unwrap();
    assert!(out.contains(r"a\u009b2Jb\u202ec\udb40\udc41"), "{out}");
    let out: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (&out["version"], &out["command"]),
        (&json!(1), &json!("list"))
    );
    assert_eq!(out["items"][0]["title"], "a\u{9b}2Jb\u{202e}c\u{e0041}");
}
