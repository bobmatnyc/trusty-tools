//! Unit tests for the #12832 helpers: query terms, document titles, the
//! editor link, handoff claim spans and the note placement.
//!
//! Why: the engine tests in `writing_tests` prove the flow; these pin each
//! helper's edges, the error arms included.
//! What: pure inputs and temp OKG trees; no model, no network.
//! Test: this module IS the test surface.

use std::path::Path;

use crate::ask::handoff_claims::{approve_commands, claims, pending_claims};
use crate::ask::okg_docs::{
    Document, Head, Sources, closest_titles, documents_of, editor_link, has_term, named_title,
    opens_title, parse_head, requested_title, same_title, terms,
};
use crate::ask::okg_index::seam;
use crate::ask::source_lookup::builds_title;
use crate::ask::writing::append_note;

fn doc(rel: &str, titles: &[&str]) -> Document {
    Document {
        rel: rel.to_string(),
        titles: titles.iter().map(|t| t.to_string()).collect(),
        source: Path::new("/okg").join(rel),
    }
}

#[test]
fn terms_trim_punctuation_and_repeats() {
    assert_eq!(
        terms("  \"Aster\" catch-up, sources? aster "),
        ["aster", "catch-up", "sources"]
    );
    assert!(terms(" -- ").is_empty());
}

#[test]
fn a_term_matches_only_at_a_word_start() {
    assert!(has_term("aster catch-up | x", "catch"));
    assert!(has_term("(noon) bell", "noon"));
    assert!(!has_term("the afternoon", "noon"));
    assert!(!has_term("source_path: a.md", "sources"));
}

#[test]
fn the_heading_is_the_first_title() {
    let head = parse_head(
        "---\ntitle: draft\nsource_id: desk\nsource_path: draft.md\n---\n\n\
         Intro line.\n# A Lantern at Noon #\n\n# Later\n",
    )
    .expect("front matter");
    assert_eq!(
        head,
        Head {
            titles: vec!["A Lantern at Noon".into(), "draft".into()],
            source_id: Some("desk".into()),
            source_path: Some("draft.md".into()),
        }
    );
    assert_eq!(parse_head("# No front matter\n"), None);
    assert_eq!(parse_head("---\ntitle: open\n"), None);
    // Front matter that is not a mapping yields no fields, not an error.
    let head = parse_head("---\n- a\n- b\n---\n# Only Heading\n").expect("front matter");
    assert_eq!(head.titles, ["Only Heading"]);
    assert_eq!(head.source_id, None);
}

/// A registry naming `desk` as a doc store at `store`.
pub(super) fn registry(okg: &Path, store: &Path) {
    std::fs::create_dir_all(okg.join("_sources")).unwrap();
    std::fs::write(
        okg.join("_sources/registry.toml"),
        format!(
            "[[sources]]\nid = \"desk\"\ncollection = \"sources\"\nadded_at = \"2026-01-01T00:00:00Z\"\n\n\
             [sources.locator.doc_store]\npath = \"{}\"\nextensions = []\nrecursive = true\n",
            store.display()
        ),
    )
    .unwrap();
}

#[test]
fn a_document_points_at_its_source_file() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = tmp.path().join("okg");
    let store = tmp.path().join("store");
    std::fs::create_dir_all(okg.join("sources")).unwrap();
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("draft.md"), "# A Lantern at Noon\n").unwrap();
    registry(&okg, &store);
    let ingested =
        "---\ntitle: draft\nsource_id: desk\nsource_path: draft.md\n---\n\n# A Lantern at Noon\n";
    std::fs::write(okg.join("sources/draft.md"), ingested).unwrap();
    // A source_path that leaves the store, or names no file, is not used.
    let escape = ingested.replace("source_path: draft.md", "source_path: ../draft.md");
    std::fs::write(okg.join("sources/escape.md"), escape).unwrap();
    let missing = ingested.replace("source_path: draft.md", "source_path: gone.md");
    std::fs::write(okg.join("sources/missing.md"), missing).unwrap();
    std::fs::write(okg.join("log.md"), "# Log\n").unwrap();

    // #13620: the files a search returning every OKG file would give.
    let files = seam::okg_files(&okg);
    let (docs, skipped) = documents_of(&okg, &files);
    assert_eq!(skipped, 0);
    let by_rel = |rel: &str| {
        docs.iter()
            .find(|d| d.rel == rel)
            .expect(rel)
            .source
            .clone()
    };
    assert_eq!(docs.len(), 3, "{docs:?}");
    assert_eq!(by_rel("sources/draft.md"), store.join("draft.md"));
    assert_eq!(by_rel("sources/escape.md"), okg.join("sources/escape.md"));
    assert_eq!(by_rel("sources/missing.md"), okg.join("sources/missing.md"));
    // #13620: only the given files are read: `log.md`, then `sources/draft.md`.
    assert_eq!(documents_of(&okg, &files[..2]).0.len(), 1);
    // A file the index still names but the disk does not is dropped.
    let gone = okg.join("sources/gone.md");
    assert!(documents_of(&okg, &[gone]).0.is_empty());
}

#[test]
fn an_unreadable_registry_points_at_the_okg_file() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = tmp.path().join("okg");
    let store = tmp.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("draft.md"), "x").unwrap();
    registry(&okg, &store);
    let head = Head {
        titles: vec!["A Lantern at Noon".into()],
        source_id: Some("desk".into()),
        source_path: Some("draft.md".into()),
    };
    let okg_file = okg.join("sources/draft.md");
    assert_eq!(
        Sources::load(&okg).source_of(&head, &okg_file),
        store.join("draft.md")
    );
    std::fs::write(okg.join("_sources/registry.toml"), "not [ valid toml").unwrap();
    assert_eq!(Sources::load(&okg).source_of(&head, &okg_file), okg_file);
}

#[test]
fn closest_titles_rank_by_shared_trigrams() {
    let docs = [
        doc("a.md", &["Harbor Lights at Dusk"]),
        doc("b.md", &["The Copper Bell Ferry"]),
        doc("c.md", &["Zzz"]),
        doc("d.md", &["The Copper Bell Ferry"]),
    ];
    assert_eq!(
        closest_titles("The Copper Harbor", &docs),
        ["The Copper Bell Ferry", "Harbor Lights at Dusk"]
    );
    assert!(closest_titles("qqq", &docs).is_empty());
}

#[test]
fn a_question_names_a_title_by_its_words() {
    let docs = [
        doc("a.md", &["A Lantern at Noon", "draft"]),
        doc("b.md", &["Lantern"]),
        doc("c.md", &["A Lantern at Noon, Revised"]),
    ];
    let named = |q: &str| named_title(q, &docs).map(|(d, t)| (d.rel.clone(), t.to_string()));
    assert_eq!(
        named("Open my draft a lantern at NOON by title."),
        Some(("a.md".into(), "A Lantern at Noon".into()))
    );
    assert_eq!(
        named("Open A Lantern at Noon (revised)"),
        Some(("c.md".into(), "A Lantern at Noon, Revised".into()))
    );
    // One-word titles and partial phrases are not a title.
    assert_eq!(named("Open my lantern draft"), None);
    assert_eq!(named("a lantern at noontime"), None);
}

/// #14319: equal titles are one open choice per source file; a path in the
/// question picks one, a file name two folders share does not.
#[test]
fn equal_titles_stay_open_until_a_path_picks_one() {
    let mut copy = doc("again/noon.md", &["Noon Lantern"]);
    copy.source = Path::new("/okg/a/noon.md").to_path_buf();
    let docs = [
        doc("a/noon.md", &["Noon Lantern", "noon"]),
        doc("b/noon.md", &["noon lantern"]),
        doc("b/quay.md", &["Noon  Lantern!"]),
        doc("c.md", &["Noon Lantern, Revised"]),
        copy,
    ];
    let open = |question: &str| -> Vec<&str> {
        let all = same_title("Noon Lantern", question, &docs);
        all.iter().map(|d| d.rel.as_str()).collect()
    };
    for (question, want) in [
        (
            "Open Noon Lantern",
            &["a/noon.md", "b/noon.md", "b/quay.md"][..],
        ),
        ("Open Noon Lantern, b/noon.md", &["b/noon.md"][..]),
        ("Open Noon Lantern, /okg/a/noon.md", &["a/noon.md"][..]),
        ("Open Noon Lantern, quay.md", &["b/quay.md"][..]),
        (
            "Open Noon Lantern, noon.md",
            &["a/noon.md", "b/noon.md"][..],
        ),
    ] {
        assert_eq!(open(question), want, "{question}");
    }
}

/// #14319: `noon.md` is the exact path of the document in the top folder, and
/// only the file name of the one in `a`; the end of a longer path is no exact
/// path.
#[test]
fn an_exact_path_counts_more_than_a_file_name() {
    let docs = [
        doc("a/noon.md", &["Noon Lantern"]),
        doc("noon.md", &["Noon Lantern"]),
    ];
    for (question, want) in [
        ("Open Noon Lantern, noon.md", &["noon.md"][..]),
        ("Open Noon Lantern, `a/noon.md`", &["a/noon.md"][..]),
        (
            "Open Noon Lantern, b/noon.md",
            &["a/noon.md", "noon.md"][..],
        ),
    ] {
        let all = same_title("Noon Lantern", question, &docs);
        let open: Vec<&str> = all.iter().map(|d| d.rel.as_str()).collect();
        assert_eq!(open, want, "{question}");
    }
}

/// #14319: an exact path does not pick its document when the message also
/// names another one by its folder or path. A folder both lie in, and a word
/// of the title, name no other document.
#[test]
fn a_named_folder_keeps_the_tie_open() {
    let docs = [
        doc("a/noon.md", &["Noon Lantern"]),
        doc("lantern/noon.md", &["Noon Lantern"]),
        doc("noon.md", &["Noon Lantern"]),
    ];
    for (question, want) in [
        (
            "Open Noon Lantern, the noon.md in folder a",
            &["a/noon.md", "noon.md"][..],
        ),
        (
            "Open Noon Lantern, noon.md and not a/noon.md",
            &["a/noon.md", "noon.md"][..],
        ),
        ("Open Noon Lantern, the noon.md in okg", &["noon.md"][..]),
        ("Open Noon Lantern at /okg/noon.md", &["noon.md"][..]),
    ] {
        let all = same_title("Noon Lantern", question, &docs);
        let open: Vec<&str> = all.iter().map(|d| d.rel.as_str()).collect();
        assert_eq!(open, want, "{question}");
    }
}

/// #14319: a path that lies only inside a longer one of the tied documents does
/// not count, and the end of a longer path still picks its document.
#[test]
fn a_path_inside_a_longer_one_does_not_count() {
    let docs = [
        doc("Copy of noon.md", &["Noon Lantern"]),
        doc("a/noon.md", &["Noon Lantern"]),
        doc("noon.md", &["Noon Lantern"]),
    ];
    for (question, want) in [
        ("Open Noon Lantern, Copy of noon.md", "Copy of noon.md"),
        ("Open Noon Lantern, /okg/Copy of noon.md", "Copy of noon.md"),
        ("Open Noon Lantern, ./a/noon.md", "a/noon.md"),
        ("Open Noon Lantern, ~/okg/a/noon.md", "a/noon.md"),
        ("Open a Noon Lantern, a/noon.md", "a/noon.md"),
        ("Open a Noon Lantern, Copy of noon.md", "Copy of noon.md"),
    ] {
        let all = same_title("Noon Lantern", question, &docs);
        let open: Vec<&str> = all.iter().map(|d| d.rel.as_str()).collect();
        assert_eq!(open, [want], "{question}");
    }
}

/// #14319: an unquoted `by title:` title ends where the next sentence starts;
/// a mark inside it does not cut it, and quotes end it for certain.
#[test]
fn a_by_title_title_ends_where_the_next_sentence_starts() {
    for (asked, want) in [
        ("Dr. Smith Notes", "Dr. Smith Notes"),
        ("Vol. 2 Notes. Give me the link.", "Vol. 2 Notes"),
        ("Why? Notes. Give me the link.", "Why? Notes"),
        ("Notes of Dr. Smith", "Notes of Dr. Smith"),
        ("\"Dr. Smith Notes\". Give me the link.", "Dr. Smith Notes"),
        ("Noon Lantern. Give me the link.", "Noon Lantern"),
        ("Noon. Lantern oil is low", "Noon"),
        ("Noon. Give me the link.", "Noon"),
    ] {
        let title = requested_title(&format!("Open my draft by title: {asked}"));
        assert_eq!(title.as_deref(), Some(want), "{asked}");
    }
}

/// #14319: a mark inside the title ends no sentence; every other mark does,
/// also one that stands where the title has a plain space.
#[test]
fn a_mark_in_a_title_ends_no_sentence() {
    let title = "Dr. Smith Notes";
    for question in [
        "Revise my dr. smith notes. Then call Ana.",
        "Fix the typo in Dr. Smith Notes",
    ] {
        assert!(builds_title(question, title), "{question}");
    }
    assert!(opens_title("Open Dr. Smith Notes. Then call Ana.", title));
    assert!(opens_title("Open Why now? Then call Ana.", "Why now?"));
    for (question, title) in [
        ("Fix the typo. Is Dr. Smith Notes done?", title),
        (
            "Update Ana, Dr. Jones is in; Dr. Smith Notes can wait",
            title,
        ),
        ("Finish by noon. Lantern oil is low.", "Noon Lantern"),
    ] {
        assert!(!builds_title(question, title), "{question}");
        assert!(!opens_title(question, title), "{question}");
    }
}

/// #14319: only a request that can mean nothing but the document opens it.
#[test]
fn only_a_plain_request_opens_a_title() {
    for question in [
        "Open my Noon Lantern draft for me.",
        "Can you pull up the Noon Lantern document?",
        "Open my draft The Noon Lantern by title in the editor",
        "Please show me my old saved draft \"Noon Lantern\" now",
        "Read Noon Lantern",
    ] {
        assert!(opens_title(question, "Noon Lantern"), "{question}");
    }
    assert!(opens_title(
        "Open my draft The Copper Bell Ferry now",
        "The Copper Bell Ferry"
    ));
    for question in [
        "Schedule a call about Noon Lantern",
        "Find a time to discuss the Noon Lantern draft",
        "Show my Noon Lantern tasks",
        "Remind me to read the Noon Lantern draft",
        "Did Ana open the Noon Lantern draft?",
        "Did you open the Noon Lantern draft?",
        "What does this mail want? \"Hi Sam. Please open the Noon Lantern draft.\"",
        "Open the Noon Lanterns draft",
        "Open",
    ] {
        assert!(!opens_title(question, "Noon Lantern"), "{question}");
    }
}

/// #14319: a build or revise verb counts only when it opens the request and
/// the title follows it in the same sentence.
#[test]
fn only_an_opening_verb_builds_a_title() {
    for question in [
        "Revise Noon Lantern",
        "please update the Noon Lantern before Friday",
        "Could you please turn quay.md, my Noon Lantern, into a poem?",
        "Will you finish \"Noon Lantern\"?",
    ] {
        assert!(builds_title(question, "Noon Lantern"), "{question}");
    }
    for question in [
        "When did you finish the Noon Lantern?",
        "You finish the Noon Lantern when?",
        "Schedule a call about Noon Lantern and make it 30 minutes",
        "What is this? \"Hi Sam, please update the Noon Lantern before Friday.\"",
        "Fix the typo. Is Noon Lantern done?",
        "Based on Noon Lantern, who is Ana?",
        "Update the Noon Lanterns",
    ] {
        assert!(!builds_title(question, "Noon Lantern"), "{question}");
    }
}

/// #13415 criterion 1: words between the determiner and the noun name the
/// same title as the plain phrasing does.
#[test]
fn modifier_words_before_the_noun_name_the_same_title() {
    let plain = requested_title("find my draft titled \"Noon Lantern\"");
    assert_eq!(plain.as_deref(), Some("Noon Lantern"));
    for question in [
        "find my saved draft titled \"Noon Lantern\"",
        "Find my Saved draft called “Noon Lantern”",
        "open our half-finished saved article named \"Noon Lantern\"",
        "find the saved draft titled \"Noon Lantern\"",
        "open the most recent saved document titled \"Noon Lantern\"",
        "find my latest saved draft titled \"Noon Lantern\"",
        "find my old saved article titled \"Noon Lantern\"",
        "find my unfinished saved article titled \"Noon Lantern\"",
        "find my saved draft titled \"Noon Lantern\" so I can write the next part",
        "Look on my desk for my saved draft titled \"Noon Lantern\"",
    ] {
        assert_eq!(requested_title(question), plain, "{question}");
    }
}

/// #13415: a determiner earlier in the sentence does not hide the phrase
/// that names the title, which matched before the slot took modifiers.
#[test]
fn an_earlier_determiner_does_not_hide_the_titled_draft() {
    for question in [
        "Open the link to the draft titled \"Noon Lantern\"",
        "Show the notes in my draft titled \"Noon Lantern\"",
        "Is the title of my draft in the document called \"Noon Lantern\"?",
    ] {
        let title = requested_title(question);
        assert_eq!(title.as_deref(), Some("Noon Lantern"), "{question}");
    }
}

/// #13415 criterion 2: no quoted title is no lookup, and neither is a
/// sentence that only mentions a draft or names another person's.
#[test]
fn a_sentence_that_only_mentions_a_draft_names_no_title() {
    for question in [
        // No quoted title.
        "my saved draft",
        "Where is my saved draft?",
        "Open my saved draft titled Noon Lantern",
        "Open my saved draft titled \"\"",
        "I finished my saved draft after \"Noon Lantern\" was read.",
        "My saved draft is titled \"Noon Lantern\".",
        // The noun belongs to another phrase.
        "My sister wrote an article titled \"Noon Lantern\".",
        "The reviewer of a draft titled \"Noon Lantern\" was kind.",
        "The app cannot find file named \"Noon Lantern\".",
        "The poem and draft titled \"Noon Lantern\" differ.",
        // Another person's document.
        "Open my friend's draft titled \"Noon Lantern\"",
        "Open my friend’s saved draft titled \"Noon Lantern\"",
        // More than three words, a line break, a comma.
        "The second very old saved draft titled \"Noon Lantern\"",
        "Read the plan\nDraft titled \"Noon Lantern\"",
        "Look at the plan, draft titled \"Noon Lantern\"",
    ] {
        assert_eq!(requested_title(question), None, "{question}");
    }
}

/// #13415: a word the lookup does not know as one for an own saved document
/// names no title: the document can be in another place.
#[test]
fn a_document_from_another_place_is_no_lookup() {
    for phrase in [
        "the Google doc",
        "my Google doc",
        "my saved Google doc",
        "the attached file",
        "my attached file",
        "the shared document",
        "our shared document",
        "the Guardian article",
        "my Guardian article",
        // Without `saved` it can be outside the OKG.
        "my latest article",
        "my latest draft",
        "our half-finished article",
        "the latest article",
        "the most recent article",
    ] {
        let question = format!("What does {phrase} titled \"Noon Lantern\" say?");
        assert_eq!(requested_title(&question), None, "{question}");
    }
}

/// #13415: a word that says the document does not exist yet is no modifier.
#[test]
fn a_document_that_does_not_exist_yet_is_no_lookup() {
    for words in [
        "new",
        "brand new",
        "brand-new",
        "next",
        "upcoming",
        "coming",
        "future",
        "forthcoming",
        "planned",
        "intended",
        "proposed",
        "unwritten",
        "to-be-written",
        "next long",
    ] {
        let question = format!("Tell me about my {words} article titled \"Noon Lantern\"");
        assert_eq!(requested_title(&question), None, "{question}");
    }
    let question = "Help me write my new article titled \"Noon Lantern\"";
    assert_eq!(requested_title(question), None);
}

/// #13415: a sentence that asks for work on a document, with the verb
/// anywhere before the noun, does not become a lookup through a modifier.
#[test]
fn a_request_for_work_before_the_noun_is_no_lookup() {
    for start in [
        "Help me write",
        "I would like to draft",
        "Could we create",
        "Let's plan",
        "I am writing",
        "I am planning",
        "Help me begin",
        "I need ideas to compose the ending of",
        "Help my team prepare",
        "I want to use",
        "Help me summarize",
        "Help me shorten",
        "I am editing",
    ] {
        let question = format!("{start} my saved article titled \"Noon Lantern\"");
        assert_eq!(requested_title(&question), None, "{question}");
    }
    // The verb inside the slot.
    let question = "Help my team write article titled \"Noon Lantern\"";
    assert_eq!(requested_title(question), None);
}

#[test]
fn the_editor_link_encodes_the_path() {
    assert_eq!(
        editor_link(Path::new("/tmp/my desk/a+b&c.md")),
        "/docs?file=/tmp/my%20desk/a%2Bb%26c.md"
    );
    assert_eq!(editor_link(Path::new("/d/é.md")), "/docs?file=/d/%C3%A9.md");
}

#[test]
fn claims_skip_hedged_and_negated_sentences() {
    let spans =
        |s: &str| -> Vec<String> { claims(s).into_iter().map(|r| s[r].to_string()).collect() };
    assert_eq!(
        spans("I handed off your request to the Architect. They will review it."),
        ["I handed off your request to the Architect."]
    );
    assert_eq!(
        spans("Done: I handed it over\nNext line."),
        ["Done: I handed it over"]
    );
    assert_eq!(
        spans("When you asked, I handed the draft off."),
        ["When you asked, I handed the draft off."]
    );
    for hedged in [
        "Nothing is handed off until you approve it.",
        "I have not handed it off.",
        "It hasn't been handed off.",
        "It will be handed off once approved.",
        "I proposed a handoff to the Architect.",
        // Review round: grammar, not a hedge list, decides.
        "She handed the keys over to Mara.",
        "Nothing has been handed off yet.",
        "The keys had been handed over to Mara.",
        "Her note read `I handed it off` verbatim.",
    ] {
        assert!(spans(hedged).is_empty(), "{hedged}");
    }
    assert_eq!(
        spans("After you asked I handed it off."),
        ["After you asked I handed it off."]
    );
    assert_eq!(
        spans("Done. Your request has been handed off to the Architect."),
        ["Your request has been handed off to the Architect."]
    );
}

#[test]
fn approve_commands_are_found_with_their_sentences() {
    let s = "Proposed. Run `ta approve izzie k-1`, then `ta approve izzie k-1 --yes`.\nAlso ta approve k-2.";
    let got: Vec<(String, String, String)> = approve_commands(s)
        .into_iter()
        .map(|(who, key, span)| (who, key, s[span].to_string()))
        .collect();
    let first = "Run `ta approve izzie k-1`, then `ta approve izzie k-1 --yes`.";
    assert_eq!(
        got,
        [
            ("izzie".into(), "k-1".into(), first.into()),
            ("izzie".into(), "k-1".into(), first.into()),
            ("k-2".into(), String::new(), "Also ta approve k-2.".into()),
        ]
    );
    assert!(approve_commands("You can approve it later.").is_empty());
    // Live mistral-small3.2 quoted the task as the command's argument; a
    // command opening its line takes the line or its fence and a lead-in.
    let span = |s: &str| -> Vec<String> {
        approve_commands(s)
            .into_iter()
            .map(|(_, _, r)| s[r].to_string())
            .collect()
    };
    let fenced =
        "Proposed. Approve it with:\n```bash\nta approve 'write a script. now' --yes\n```\nDone.";
    let got = approve_commands(fenced);
    assert_eq!((got[0].0.as_str(), got[0].1.as_str()), ("write", "a"));
    assert_eq!(
        span(fenced),
        ["Approve it with:\n```bash\nta approve 'write a script. now' --yes\n```"]
    );
    assert_eq!(
        span("Run:\n\n`ta approve \"a b. c\"`\n\nThen wait."),
        ["Run:\n\n`ta approve \"a b. c\"`"]
    );
    assert_eq!(
        span("Use `ta approve a \"b. c\"`. Then wait."),
        ["Use `ta approve a \"b. c\"`."]
    );
}

#[test]
fn pending_claims_skip_hedged_sentences() {
    let spans = |s: &str| -> Vec<String> {
        pending_claims(s)
            .into_iter()
            .map(|r| s[r].to_string())
            .collect()
    };
    assert_eq!(
        spans("Done. The task has been proposed and is awaiting your approval. Next."),
        ["The task has been proposed and is awaiting your approval."]
    );
    assert_eq!(spans("I proposed it."), ["I proposed it."]);
    // A closing quote stays with the sentence it ends (live, #12832).
    assert_eq!(
        spans("Task: \"Export it.\" It is awaiting your approval. Next."),
        ["It is awaiting your approval."]
    );
    // Review round, criterion 1: a quotation is not the assistant's own
    // statement, so it is never a claim.
    assert!(spans("He wrote \"It is awaiting your approval.\" Then.").is_empty());
    for hedged in [
        "Nothing is pending your approval.",
        "Once proposed, it will be awaiting your approval.",
        "I can propose it to the Architect.",
    ] {
        assert!(spans(hedged).is_empty(), "{hedged}");
    }
}

#[test]
fn a_note_goes_before_the_thread_name_line() {
    let mut answer = "Body.\n\nthread-name: open lantern".to_string();
    append_note(&mut answer, "Note.");
    assert_eq!(answer, "Body.\n\nNote.\n\nthread-name: open lantern");
    let mut answer = "Body.\n".to_string();
    append_note(&mut answer, "Note.");
    assert_eq!(answer, "Body.\n\nNote.");
}

/// Why: #13237 — a file-save or source notice goes before a closing name
/// line in every marker form the window's filter accepts, and an answer that
/// is only the name line keeps it last.
#[test]
fn a_note_goes_before_a_marked_thread_name_line() {
    for name in [
        "**thread-name:** open lantern",
        "> `thread-name:` open lantern",
    ] {
        let mut answer = format!("Body.\n\n{name}\n\n");
        append_note(&mut answer, "Note.");
        assert_eq!(answer, format!("Body.\n\nNote.\n\n{name}"));
    }
    let mut answer = "thread-name: open lantern".to_string();
    append_note(&mut answer, "Note.");
    assert_eq!(answer, "Note.\n\nthread-name: open lantern");
}
