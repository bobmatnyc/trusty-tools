//! The literal rule of section 4, question side and memory side (#14232).

use super::matcher::{Match, Matcher};
use super::question::{MAX_LITERALS, Question, literal_texts};

/// How `memory` holds the only literal of `question`; `None` without one.
fn held(question: &str, memory: &str) -> Option<Match> {
    let q = Question::parse(question);
    assert!(q.literals.len() <= 1, "{question}: {:?}", q.literals);
    q.literals.first()?;
    let mut best = [Match::None];
    let matcher = Matcher::new(&q.literals).expect("pattern");
    assert!(matcher.scan(memory, &mut best, || true));
    Some(best[0])
}

/// Section 4.6, row by row.
#[test]
fn every_row_of_the_test_vector_table() {
    const HASH: &str = "620d0e4ee3a1b2c3d4e5f60718293a4b5c6d7e8f";
    for (question, memory, want) in [
        ("#5290", "see owner/repo#5290.", Some(Match::Exact)),
        ("epic 5290", "#5290's follow-up", Some(Match::Exact)),
        // The scan reads the fact key as a text of its own.
        ("#5290", "pr:5290/state", Some(Match::Exact)),
        ("#5290", "took 5290 ms", Some(Match::Plain)),
        ("5290", "took 5290 ms", Some(Match::Exact)),
        ("#5290", "#52901", Some(Match::None)),
        ("#5290", "#529", Some(Match::None)),
        ("#5290", "#5291", Some(Match::None)),
        ("it took 5290 ms", "it took 5290 ms", None),
        (
            "fuse_bm25_into_recall",
            "fuse the bm25 list into recall",
            Some(Match::None),
        ),
        ("v1.1.3", "1.1.3", Some(Match::Exact)),
        ("v1.1.3", "v1.1.3,", Some(Match::Exact)),
        ("v1.1.3", "v1.1.30", Some(Match::None)),
        ("v1.1.3", "1.1.3-rc1", Some(Match::None)),
        ("620d0e4ee3", HASH, Some(Match::Exact)),
        ("is this read-only?", "this is read-only", None),
        ("PRs 5290 and 5291", "PR 5290", Some(Match::Exact)),
        ("PRs 5290 and 5291", "PR 5291", Some(Match::None)),
        (
            "what does PalaceHandle's open do?",
            "PalaceHandle opens the store",
            Some(Match::Exact),
        ),
    ] {
        assert_eq!(held(question, memory), want, "{question:?} in {memory:?}");
    }
    assert_eq!(literal_texts("PRs 5290 and 5291"), ["#5290"]);
}

/// Section 4.3 beyond the table.
#[test]
fn a_name_must_stand_alone_in_the_memory() {
    for (question, memory, want) in [
        ("PalaceHandle", "a PalaceHandleRef", Match::None),
        ("PalaceHandle", "a palacehandle", Match::Exact),
        (
            "fuse_bm25_into_recall",
            "fuse_bm25_into_recall_v2",
            Match::None,
        ),
        ("bm25", "tools/bm25.rs", Match::Exact),
        ("x86-64", "linux-x86-64", Match::None),
        ("x86-64", "x86-64/avx", Match::Exact),
        ("candidates.rs", "my-candidates.rs", Match::None),
        ("candidates.rs", "engine/candidates.rs:277", Match::Exact),
        ("1.1.3", "v1.1.3", Match::Exact),
        ("1.1.3", "1.1.3.4", Match::None),
        ("620d0e4ee3", "a620d0e4ee3", Match::None),
        ("620d0e4ee3", "620d0e4ee3xyz", Match::None),
    ] {
        assert_eq!(held(question, memory), Some(want), "{question} in {memory}");
    }
}

/// A literal finds its own text, in whatever case that text is written.
#[test]
fn a_literal_matches_its_own_text_in_any_case() {
    for (literal, kind) in [
        ("PR 5290", "issue"),
        ("PalaceHandle", "inner capital"),
        ("fuse_bm25_into_recall", "underscore"),
        ("RoomGate::admits", "path of parts"),
        ("bm25x", "letters and digits"),
        ("x86-64", "hyphen"),
        ("v1.1.3-rc1", "version"),
        ("620d0e4ee3", "hexadecimal"),
        ("6f9619ff-8b86-4011-b42d-00c04fc964ff", "uuid"),
        ("tools/bm25.rs", "file"),
        ("`rota`", "backticks"),
        // A capital sigma is written another way at the end of a word.
        (
            "`\u{39f}\u{394}\u{39f}\u{3a3}`",
            "final sigma, asked in capitals",
        ),
        (
            "`\u{3bf}\u{3b4}\u{3bf}\u{3c2}`",
            "final sigma, asked in small letters",
        ),
        (
            "\u{39f}\u{394}\u{39f}\u{3a3}_\u{39f}\u{394}\u{39f}\u{3a3}",
            "final sigma before an underscore",
        ),
        // Its lowercase is two characters.
        ("\u{130}zmir.md", "dotted capital I at the start"),
        ("plan_D\u{130}Z", "dotted capital I inside"),
    ] {
        let text = literal.trim_matches('`');
        let mixed: String = (text.chars().enumerate())
            .flat_map(|(at, c)| match at % 2 {
                0 => c.to_uppercase().collect::<Vec<_>>(),
                _ => c.to_lowercase().collect(),
            })
            .collect();
        for memory in [
            text.to_string(),
            text.to_uppercase(),
            text.to_lowercase(),
            mixed,
        ] {
            let memory = format!("see {memory}, then go on");
            assert_eq!(
                held(literal, &memory),
                Some(Match::Exact),
                "{kind}: {memory}"
            );
        }
    }
}

#[test]
fn a_question_yields_its_literals_in_order() {
    for (question, want, only) in [
        (
            "What about PR 5290 and PalaceHandle?",
            vec!["#5290", "PalaceHandle"],
            false,
        ),
        (
            "what mentions PalaceHandle and #5290",
            vec!["PalaceHandle", "#5290"],
            false,
        ),
        (
            "show me the memories about owner/repo#5290",
            vec!["#5290"],
            true,
        ),
        ("the pull request #5290's", vec!["#5290"], true),
        ("#5290 #5290 PR 5290", vec!["#5290"], true),
        ("5290?", vec!["5290"], true),
        ("merged 5290", vec![], false),
        ("trusty-memory", vec!["trusty-memory"], true),
        ("how does trusty-memory work", vec![], false),
        ("what is `trusty-memory`?", vec!["trusty-memory"], true),
        ("see candidates.rs:277.", vec!["candidates.rs"], false),
        ("Is it safe to share across a thread?", vec![], false),
        ("", vec![], false),
    ] {
        assert_eq!(literal_texts(question), want, "{question}");
        assert_eq!(Question::parse(question).literal_only, only, "{question}");
    }
}

#[test]
fn literals_past_the_limit_are_named_as_skipped() {
    let question: String = (0..10).map(|n| format!("#{} ", 5290 + n)).collect();
    let q = Question::parse(&question);
    assert_eq!(q.literals.len(), MAX_LITERALS);
    assert_eq!(q.skipped, ["#5298", "#5299"]);
    assert!(q.literal_only);
}

#[test]
fn supplied_literals_replace_the_questions_own() {
    let supplied = ["#5290", "recall", "two words", "#5290"].map(String::from);
    let q = Question::with_supplied("what about #1234 then", &supplied);
    let shown: Vec<_> = q.literals.iter().map(|l| l.shown.as_str()).collect();
    assert_eq!(shown, ["#5290", "recall"]);
    assert_eq!(q.skipped, ["two words"]);
    assert!(!q.literal_only);
    assert!(Question::with_supplied("#1234", &[]).literals.is_empty());
}

/// Every literal of a supplied entry is looked up, or named as skipped.
#[test]
fn a_supplied_entry_can_hold_several_literals() {
    let supplied = ["#5290 and #5291".to_string(), "PalaceHandle #5290".into()];
    let q = Question::with_supplied("what about them", &supplied);
    let shown: Vec<_> = q.literals.iter().map(|l| l.shown.as_str()).collect();
    assert_eq!(shown, ["#5290", "#5291", "PalaceHandle"]);
    assert!(q.skipped.is_empty(), "{:?}", q.skipped);

    let many: String = (0..10).map(|n| format!("#{} ", 5290 + n)).collect();
    let q = Question::with_supplied("what about them", &[many]);
    assert_eq!(q.literals.len(), MAX_LITERALS);
    assert_eq!(q.skipped, ["#5298", "#5299"]);
}

/// A pasted token of 8 KB is not looked up: it is named, shortened, and takes
/// no place from the number beside it.
#[test]
fn a_very_long_token_is_skipped_and_named_in_short() {
    let long = "aB".repeat(4000);
    let prompt = format!("{long} and #5290 again");
    // The hook reads the literals first and supplies them; both ways agree.
    for q in [
        Question::parse(&prompt),
        Question::with_supplied("what about them", &literal_texts(&prompt)),
        Question::with_supplied("what about them", &[long.clone(), "#5290".into()]),
    ] {
        let shown: Vec<_> = q.literals.iter().map(|l| l.shown.as_str()).collect();
        assert_eq!(shown, ["#5290"]);
        let [skipped] = q.skipped.as_slice() else {
            panic!("one skipped token expected: {}", q.skipped.len());
        };
        assert!(skipped.starts_with("aBaB") && skipped.ends_with('\u{2026}'));
        assert!(skipped.len() < 64, "{skipped}");
    }
    let words = Question::with_supplied("", &["two words ".repeat(900)]);
    assert!(
        words.skipped[0].len() < 64,
        "an unusable entry is short too"
    );

    // The limit is 128 bytes.
    for (len, looked_up) in [(128, 1), (129, 0)] {
        let name = format!("aB{}", "c".repeat(len - 2));
        let q = Question::parse(&format!("where is {name} used"));
        assert_eq!(q.literals.len(), looked_up, "{len}");
        assert_eq!(q.skipped.len(), 1 - looked_up, "{len}");
    }
}

#[test]
fn overlapping_literals_are_all_found() {
    let q = Question::parse("`tools` tools/bm25.rs bm25.rs");
    assert_eq!(q.literals.len(), 3);
    let mut best = [Match::None; 3];
    let matcher = Matcher::new(&q.literals).expect("pattern");
    assert!(matcher.scan("see tools/bm25.rs", &mut best, || true));
    assert_eq!(best, [Match::Exact; 3]);
}

#[test]
fn the_pass_stops_when_told_to() {
    let q = Question::parse("#5290");
    let matcher = Matcher::new(&q.literals).expect("pattern");
    let mut best = [Match::None];
    assert!(!matcher.scan("#5290", &mut best, || false));
    assert_eq!(best, [Match::None]);
}
