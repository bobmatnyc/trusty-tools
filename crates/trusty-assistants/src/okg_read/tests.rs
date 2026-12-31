//! Tests of the `ta okg` read verbs over two invented trees (#14392).
//!
//! `alpha` and `beta` share titles, ids and link targets on purpose, so a
//! read that crossed from one tree into the other would show.

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::cli::{Common, ReadVerb, refusal, render};
use super::links::{Direction, LinkState, Neighbour};
use super::page::{MAX_LIMIT, Page};
use super::query::Field;
use super::size::{
    MAX_BODY, MAX_FIELD, MAX_ITEMS, MAX_LISTED, MAX_REPLY, MAX_VALUE, prefix, printed_len,
};
use super::{Answer, Entry, Okg, OkgReadError, RefusalKind};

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

/// Why (#14392): `show` gives a whole entry, so it could leak the most.
/// What: every entry of `alpha`, three of them with an id that `beta` has
/// too, holds nothing of `beta`; an id only `beta` has is refused, also by
/// the way through the links in `alpha`.
/// Test: itself.
#[test]
fn show_holds_nothing_of_the_other_tree() {
    let root = two_trees();
    let (alpha, beta) = (open(&root, "alpha"), open(&root, "beta"));
    let listed = alpha.list(None, &all()).unwrap();
    assert_eq!(listed.total, 5);
    for id in ids(&listed) {
        let shown = serde_json::to_string(&alpha.show(id, &all()).unwrap()).unwrap();
        for foreign in ["BETAONLY", "Betatype", "orgs/zenith", "shared/", "beta"] {
            assert!(!shown.contains(foreign), "{foreign} in {shown}");
        }
    }
    let theirs = beta.show("orgs/zenith", &all()).unwrap();
    assert!(theirs.body.text.contains("BETAONLY"));
    for id in ["orgs/zenith", "shared/zenith", "shared/acme"] {
        let error = alpha.show(id, &all()).err().unwrap();
        assert!(matches!(error, OkgReadError::UnknownEntry(_)), "{id}");
    }
    let error = alpha.show("../beta/okg/orgs/zenith", &all()).err().unwrap();
    assert!(matches!(error, OkgReadError::InvalidId(_)));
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
            ],
            "sources_total": 3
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

/// The arguments every verb takes, for `instance`.
fn common(instance: &str, json: bool, cursor: Option<&str>) -> Common {
    Common {
        instance: instance.to_string(),
        json,
        limit: None,
        cursor: cursor.map(str::to_string),
    }
}

fn show(instance: &str, id: &str, json: bool, cursor: Option<&str>) -> ReadVerb {
    ReadVerb::Show {
        common: common(instance, json, cursor),
        id: id.to_string(),
    }
}

/// Why (#14392): a remote caller cannot open the file, so `show` is all of it.
/// What: every property in file order, the body, the sources and the same
/// relations `neighbours` gives.
/// Test: itself.
#[test]
fn show_gives_the_whole_entry() {
    let root = two_trees();
    let out = render(root.path(), &show("alpha", "notes/plan", true, None)).unwrap();
    assert!(!out.contains("BETAONLY"), "{out}");
    let shown: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(shown["command"], "show");
    assert_eq!(shown["entry"]["title"], "The Harbour Plan");
    assert_eq!(shown["entry"]["type"], "Note");
    assert_eq!(shown["entry"]["sources_total"], 3);
    let properties = shown["properties"].as_array().unwrap();
    let names: Vec<_> = properties.iter().map(|p| &p["name"]).collect();
    let want = [
        "type",
        "title",
        "about",
        "source_id",
        "source_kind",
        "source_item_id",
        "source_timestamp",
        "trust",
        "sources",
    ];
    assert_eq!(names, want);
    assert_eq!(shown["properties_total"], 9);
    assert_eq!(
        properties[8]["value"],
        json!([{"resource": "file:plan.txt"}, "old/plan.txt"])
    );
    let body = "First the crane.\nThen the Café\nneeds a new roof before winter.\n";
    assert_eq!(shown["body"]["text"], body);
    assert_eq!(shown["body"]["total"], body.len());
    assert_eq!(shown["body"]["cut"], false);
    assert!(shown["next_cursor"].is_null());
    let okg = open(&root, "alpha");
    let near = okg.neighbours("notes/plan", &page(50, None)).unwrap();
    assert_eq!(shown["links"]["total"], near.total);
    assert_eq!(
        shown["links"]["items"],
        serde_json::to_value(near.items).unwrap()
    );
}

/// `alpha` with one more entry `notes/long`, holding `body`.
fn with_long(body: &str) -> TempDir {
    let root = two_trees();
    let text = format!("---\ntype: Note\n---\n{body}");
    write(&root.path().join("alpha/okg"), "notes/long.md", &text);
    root
}

/// Why (#14392): a cut text must say so, and lose nothing.
/// What: the pieces follow each other and together are the body.
/// Test: itself.
#[test]
fn a_long_body_comes_in_pieces() {
    let body = "Größe \"x\"\n".repeat(20_000);
    let root = with_long(&body);
    let okg = open(&root, "alpha");
    let (mut text, mut cursor, mut pieces) = (String::new(), None, 0);
    loop {
        let shown = okg
            .show("notes/long", &page(50, cursor.as_deref()))
            .unwrap();
        assert_eq!(
            (shown.body.from, shown.body.total),
            (text.len(), body.len())
        );
        // The two quotes of a JSON string.
        assert!(printed_len(&shown.body.text) <= MAX_BODY + 2);
        text += &shown.body.text;
        assert_eq!(shown.body.end, text.len());
        assert_eq!(shown.body.cut, text.len() < body.len());
        assert_eq!(shown.next_cursor.is_some(), shown.body.cut);
        pieces += 1;
        cursor = shown.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(text, body);
    assert!(pieces > 1, "{pieces}");
}

/// Why (#14392): a piece of another text after the first piece of this one
/// would read as one text.
/// Test: itself.
#[test]
fn a_body_cursor_of_another_text_is_refused() {
    let body = "word ".repeat(20_000);
    let root = with_long(&body);
    let copy = format!("---\ntype: Note\n---\n{body}");
    write(&root.path().join("alpha/okg"), "notes/copy.md", &copy);
    write(&root.path().join("beta/okg"), "notes/long.md", &copy);
    let okg = open(&root, "alpha");
    let first = okg.show("notes/long", &all()).unwrap();
    let cursor = first.next_cursor.unwrap();
    let next = page(50, Some(&cursor));
    assert!(okg.show("notes/long", &next).is_ok());
    let refused = |okg: &Okg, id: &str, page: &Page| {
        let answer = okg.show(id, page);
        assert!(matches!(answer, Err(OkgReadError::StaleCursor)), "{page:?}");
    };
    refused(&okg, "notes/copy", &next);
    refused(&open(&root, "beta"), "notes/long", &next);
    let (at, sum) = cursor.split_once('.').unwrap();
    let moved = format!("{}.{sum}", at.parse::<usize>().unwrap() + 1);
    for bad in ["", "x", "0.x", "999999999.x", moved.as_str()] {
        refused(&okg, "notes/long", &page(50, Some(bad)));
    }
    let changed = format!("{copy}!");
    write(&root.path().join("alpha/okg"), "notes/long.md", &changed);
    refused(&open(&root, "alpha"), "notes/long", &next);
}

/// Why (#14392): a caller must act on a refusal without reading its text.
/// What: each sort of refusal has its kind in the JSON, and every one of
/// them is a refusal, not a failed read.
/// Test: itself.
#[test]
fn every_refusal_has_its_kind() {
    let root = two_trees();
    link(&root.path().join("beta"), &root.path().join("linked"));
    let empty_query = ReadVerb::Search {
        common: common("alpha", true, None),
        text: vec!["-".to_string()],
    };
    let cases = [
        (show("gamma", "notes/plan", true, None), "not_found"),
        (show("alpha", "notes/absent", true, None), "not_found"),
        // One entry has this title: still no id, and not ambiguous.
        (show("alpha", "Acme", true, None), "not_found"),
        // A link out of the tree is not told apart from nothing.
        (show("alpha", "orgs/zenith", true, None), "not_found"),
        (show("alpha", "Bob", true, None), "ambiguous"),
        (show("alpha", "notes/plan", true, Some("1.x")), "changed"),
        (show("../beta", "notes/plan", true, None), "invalid_input"),
        (show("alpha", "../plan", true, None), "invalid_input"),
        (empty_query, "invalid_input"),
        (show("linked", "notes/plan", true, None), "unreadable"),
        (show("alpha", "notes/half", true, None), "unreadable"),
    ];
    for (verb, want) in cases {
        let error = render(root.path(), &verb).unwrap_err();
        let line: Value = serde_json::from_str(&refusal(&error)).unwrap();
        assert_eq!(line["error"]["kind"], want, "{verb:?}: {line}");
        assert_eq!(line["version"], 1);
        assert_eq!(line["error"]["message"], error.to_string());
        let error = error.downcast_ref::<OkgReadError>().unwrap();
        assert!(error.is_refusal(), "{verb:?}");
    }
    // `neighbours` finds an entry by the same rule.
    let error = open(&root, "alpha").neighbours("Bob", &all()).unwrap_err();
    assert_eq!(error.kind(), RefusalKind::Ambiguous);
}

/// Why (#14392): the JSON may leave this machine; a path is the log's.
/// Test: itself.
#[test]
fn a_failed_read_names_no_path_in_json() {
    let inner = trusty_okf::OkfError::PathEscape("/private/place".into());
    let error = OkgReadError::Read(inner);
    assert!(!error.is_refusal());
    assert!(error.to_string().contains("/private/place"));
    let line = refusal(&error.into());
    assert!(line.contains("\"unreadable\""), "{line}");
    assert!(!line.contains("private"), "{line}");
}

/// Why (#14392): a list cut without its total looks complete.
/// Test: itself.
#[test]
fn sources_and_candidates_are_capped_with_their_total() {
    let root = two_trees();
    let tree = root.path().join("alpha/okg");
    let sources: String = (0..13).map(|n| format!("  - file-{n}\n")).collect();
    for n in 0..12 {
        let text = format!("---\ntype: Twin\ntitle: Twin\nsources:\n{sources}---\n");
        write(&tree, &format!("twins/t{n:02}.md"), &text);
    }
    let text = "---\ntype: Hub\nsees: \"[[Twin]]\"\n---\n";
    write(&tree, "notes/hub.md", text);
    let okg = open(&root, "alpha");
    let twins = okg.list(Some("Twin"), &all()).unwrap();
    assert_eq!(twins.total, 12);
    for twin in &twins.items {
        assert_eq!((twin.sources.len(), twin.sources_total), (MAX_LISTED, 13));
    }
    let hub = okg.neighbours("notes/hub", &all()).unwrap();
    let link = &hub.items[0];
    assert_eq!(
        (link.candidates.len(), link.candidates_total),
        (MAX_LISTED, 12)
    );
    let verb = ReadVerb::Neighbours {
        common: common("alpha", false, None),
        id: "notes/hub".to_string(),
    };
    let text = render(root.path(), &verb).unwrap();
    assert!(text.contains("twins/t09 and 2 more)"), "{text}");
    // A resolved and an unresolved link have no candidates.
    let near = okg.neighbours("people/jose", &all()).unwrap();
    let totals: Vec<_> = near.items.iter().map(|n| n.candidates_total).collect();
    assert_eq!(totals, [2, 0, 0, 0]);
}

/// Why (#14392): a caller takes at most 1 MiB, whatever a tree holds.
/// What: twelve entries share a title, each part as long as it can print, and
/// a hub names them under 40 labels. Every verb answers under the limit, a
/// page that is cut short leads on, and no item is lost.
/// Test: itself.
#[test]
fn no_reply_is_over_the_limit() {
    let root = tempfile::tempdir().unwrap();
    let tree = root.path().join("big/okg");
    // Three bytes in the file, six when printed.
    let wide = format!("Wide {}", "\u{202e}".repeat(700));
    let sources: String = (0..30).map(|n| format!("  - \"{n}{wide}\"\n")).collect();
    let body = format!("wide {}\n", "\u{202e}".repeat(30_000));
    let front = |n: usize| format!("type: \"{n}{wide}\"\ntitle: \"{wide}\"\nsources:\n{sources}");
    for n in 0..12 {
        let text = format!("---\n{}---\n{body}", front(n));
        write(&tree, &format!("wide/w{n:02}.md"), &text);
    }
    let labels: String = (0..40)
        .map(|n| format!("sees{n:02}: \"[[{wide}]]\"\n"))
        .collect();
    let text = format!(
        "---\n{}{labels}---\n{body}",
        front(99).replace(": \"Wide", ": \"Hub")
    );
    write(&tree, "hub.md", &text);
    let big = |json: bool, cursor: Option<&str>| Common {
        limit: Some(MAX_LIMIT),
        ..common("big", json, cursor)
    };
    let text = || vec!["wide".to_string()];
    let id = || "hub".to_string();
    // Each of them for one page, and how many items all pages hold.
    type Verb<'a> = &'a dyn Fn(Common) -> ReadVerb;
    let verbs: [(Verb<'_>, usize); 6] = [
        (&|common| ReadVerb::Types { common }, 13),
        (&|common| ReadVerb::List { common, kind: None }, 13),
        (
            &|common| ReadVerb::Suggest {
                common,
                text: text(),
            },
            12,
        ),
        (
            &|common| ReadVerb::Search {
                common,
                text: text(),
            },
            13,
        ),
        (&|common| ReadVerb::Neighbours { common, id: id() }, 40),
        (&|common| ReadVerb::Show { common, id: id() }, 40),
    ];
    for (n, (verb, total)) in verbs.into_iter().enumerate() {
        let plain = render(root.path(), &verb(big(false, None))).unwrap();
        assert!(plain.len() <= MAX_REPLY, "verb {n}: {}", plain.len());
        let (mut seen, mut cursor) = (0, None::<String>);
        loop {
            let out = render(root.path(), &verb(big(true, cursor.as_deref()))).unwrap();
            assert!(out.len() <= MAX_REPLY, "verb {n}: {}", out.len());
            let answer: Value = serde_json::from_str(&out).unwrap();
            let list = if n == 5 { &answer["links"] } else { &answer };
            assert_eq!(list["total"], total, "verb {n}");
            let items = list["items"].as_array().unwrap();
            assert!(
                !items.is_empty() && printed_len(items) <= MAX_ITEMS + 2,
                "verb {n}"
            );
            if n == 5 {
                assert!(list["next_cursor"].is_string() && items.len() < total);
                break;
            }
            seen += items.len();
            cursor = answer["next_cursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                assert_eq!(seen, total, "verb {n}");
                break;
            }
        }
    }
}

/// Why (#14392): every limit counts printed bytes, so the count must be the
/// one of the output.
/// Test: itself.
#[test]
fn a_printed_length_is_the_length_printed() {
    let text = "a\"\\\n\t\r\u{8}\u{c}\u{1}\u{7f}\u{9b}é語\u{202e}\u{feff}\u{1f600}\u{e0041}";
    // Without the two quotes of a JSON string.
    let printed = |s: &str| printed_len(&s) - 2;
    for max in 0..=printed(text) {
        let part = prefix(text, max);
        assert!(printed(part) <= max, "{max}: {part:?}");
        if let Some(c) = text[part.len()..].chars().next() {
            assert!(printed(&format!("{part}{c}")) > max, "{max}: {part:?}");
        }
    }
    assert_eq!(prefix(text, printed(text)), text);
}

/// Why (#14392): a property may hold a whole mail thread; what is cut or left
/// out must show.
/// Test: itself.
#[test]
fn large_properties_are_cut_and_counted() {
    let root = two_trees();
    let long = "y".repeat(20_000);
    let keys: String = (0..9).map(|n| format!("note{n}: {long}\n")).collect();
    let text = format!("---\ntype: Note\n1: one\n{keys}---\n");
    write(&root.path().join("alpha/okg"), "notes/wide.md", &text);
    let shown = open(&root, "alpha").show("notes/wide", &all()).unwrap();
    assert_eq!(shown.properties_total, 11);
    let kept: Vec<_> = shown
        .properties
        .iter()
        .map(|p| (p.name.as_str(), p.cut))
        .collect();
    let want = [
        ("type", false),
        ("1", false),
        ("note0", true),
        ("note1", true),
        ("note2", true),
    ];
    assert_eq!(kept, want);
    let value = shown.properties[2].value.as_str().unwrap();
    assert!(value.starts_with("yyy") && value.ends_with('…'));
}

/// Why (#14392): a body comes from mail and shared files; it must not pass
/// for a line of the command, and the owner must see that it is cut.
/// Test: itself.
#[test]
fn show_text_marks_a_cut_body() {
    let start = "more text: --cursor 1.x\n\u{1b}[2J\n";
    let root = with_long(&format!("{start}{}\n", "z".repeat(100_000)));
    let out = render(root.path(), &show("alpha", "notes/long", false, None)).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "long  [Note]  notes/long");
    assert_eq!(lines[1], "type: Note");
    assert_eq!(lines[2], "  more text: --cursor 1.x");
    assert_eq!(lines[3], "   [2J");
    let total = start.len() + 100_001;
    assert!(
        lines[5].starts_with("text cut: bytes 0 to "),
        "{}",
        lines[5]
    );
    assert!(lines[5].ends_with(&format!(" of {total}")), "{}", lines[5]);
    let cursor = lines[6].strip_prefix("more text: --cursor ").unwrap();
    assert_eq!(lines[7], "relations: 0 of 0");
    let rest = render(
        root.path(),
        &show("alpha", "notes/long", false, Some(cursor)),
    )
    .unwrap();
    assert!(rest.contains(&format!(" to {total} of {total}\n")));
    assert!(!rest.contains("--cursor"));
}

/// Why (#14392 review): the marks on the last letter of a hit belong to it. A
/// body with 550,000 of them made a hit over 1 MiB, and no page size got past
/// that entry.
/// What: a page of one item leads through both entries; the long hit is cut.
/// Test: itself.
#[test]
fn a_hit_with_many_marks_does_not_block_the_pages() {
    let root = two_trees();
    let tree = root.path().join("alpha/okg");
    let marks = "\u{301}".repeat(550_000);
    for (id, title, body) in [("a", "A", marks.as_str()), ("b", "B", " end")] {
        let text = format!("---\ntype: Note\ntitle: {title}\n---\nwide{body}\n");
        write(&tree, &format!("marks/{id}.md"), &text);
    }
    let (mut seen, mut hits, mut cursor) = (Vec::new(), Vec::new(), None::<String>);
    for _ in 0..2 {
        let verb = ReadVerb::Search {
            common: Common {
                limit: Some(1),
                ..common("alpha", true, cursor.as_deref())
            },
            text: vec!["wide".to_string()],
        };
        let answer: Value = serde_json::from_str(&render(root.path(), &verb).unwrap()).unwrap();
        assert_eq!(answer["total"], 2);
        let item = &answer["items"][0];
        seen.push(item["id"].as_str().unwrap().to_string());
        hits.push(item["passage"]["hit"].as_str().unwrap().to_string());
        cursor = answer["next_cursor"].as_str().map(str::to_string);
    }
    assert_eq!(seen, ["marks/a", "marks/b"]);
    assert_eq!(cursor, None);
    assert!(hits[0].starts_with("wide\u{301}") && hits[0].ends_with('…'));
    assert!(printed_len(&hits[0]) <= MAX_FIELD + 2);
    assert_eq!(hits[1], "wide");
}

/// Why (#14392 review): `null` for a value the file does have is wrong, and so
/// is "cut" for one that is whole.
/// Test: itself.
#[test]
fn a_property_has_the_value_of_the_file() {
    let root = two_trees();
    let (fits, over) = ("y".repeat(MAX_VALUE), "y".repeat(MAX_VALUE + 1));
    let text = format!(
        "---\nratio: .nan\nmany: [.inf, -.inf, 1.5, {{1: .nan}}]\nnone: null\n\
         fits: {fits}\nover: {over}\n---\n"
    );
    write(&root.path().join("alpha/okg"), "notes/values.md", &text);
    let shown = open(&root, "alpha").show("notes/values", &all()).unwrap();
    let got: Vec<_> = shown
        .properties
        .into_iter()
        .map(|p| (p.value, p.cut))
        .collect();
    assert_eq!(got[0], (json!(".nan"), false));
    assert_eq!(
        got[1],
        (json!([".inf", "-.inf", 1.5, {"1": ".nan"}]), false)
    );
    assert_eq!(got[2], (json!(null), false));
    assert_eq!(got[3], (json!(fits), false));
    assert!(got[4].1 && got[4].0.as_str().unwrap().ends_with('…'));
}
