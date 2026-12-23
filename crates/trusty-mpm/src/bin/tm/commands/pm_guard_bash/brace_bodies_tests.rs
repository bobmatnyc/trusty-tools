//! Unit tests for the body scanner (#14108).

use super::super::body_reading::{in_bodies, read_as};
use super::super::split_shell_segments_raw;
use super::*;

/// [`with_bodies`] with the bodies read, as an opted-in rule calls it.
fn added<'a>(command: &'a str, segments: Vec<&'a str>) -> Vec<&'a str> {
    read_as(Reading::Bodies, || with_bodies(command, segments))
}

/// The segments [`split_bodies`] reads, trimmed.
fn read(command: &str) -> Vec<&str> {
    let segments = split_shell_segments_raw(command);
    read_as(Reading::Bodies, || split_bodies(command, segments))
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

#[test]
fn each_body_form_is_cut_14108() {
    for (command, expected) in [
        ("repeat 2 { a b }", vec!["repeat 2", "{ a b", "}"]),
        ("repeat 2 {a b}", vec!["repeat 2", "{", "a b", "}"]),
        ("repeat 2 a b", vec!["repeat 2", "a b"]),
        ("for x (a b) { c }", vec!["for x (a b)", "{ c", "}"]),
        ("f(){a}; f", vec!["f()", "{", "a", "}", "f"]),
        (
            "if [[ a ]] { b } else { c }",
            vec!["if [[ a ]]", "{ b", "}", "else { c", "}"],
        ),
        ("{ a } always { b }", vec!["{ a", "}", "always", "{ b", "}"]),
        ("{ a; } > f", vec!["{ a", "} > f"]),
    ] {
        assert_eq!(read(command), expected, "{command}");
    }
}

#[test]
fn text_that_is_no_body_is_not_cut_14108() {
    for command in [
        "echo {a,b} ${x} '{ a }' { b }",
        "find . -exec grep x {} +",
        "for x in {1..3} {a,b}",
        "cat <<'E'\nrepeat 2 { a }\nE",
        "echo $(repeat 2 { a })",
        "arr=(a b) b",
        "cp (a|b) c",
        "ls # f() { a }",
    ] {
        let whole = split_shell_segments_raw(command);
        assert_eq!(added(command, whole.clone()), whole, "{command}");
    }
}

/// Prose may hold an unpaired quote: it hides no body and opens none.
#[test]
fn an_apostrophe_in_data_or_a_comment_cuts_nothing_14108() {
    let data = "cat > n.md <<'E'\nit's { a }\nE";
    let whole = split_shell_segments_raw(data);
    assert_eq!(added(data, whole.clone()), whole);
    assert_eq!(
        read("ls # it's\nrepeat 2 { a }"),
        ["ls # it's", "repeat 2", "{ a", "}"]
    );
}

/// Each segment stays, in place, beside its pieces.
#[test]
fn with_bodies_only_adds_segments_14108() {
    let command = "a; repeat 2 { b }; c";
    assert_eq!(
        added(command, split_shell_segments_raw(command)),
        ["a", " repeat 2 { b }", " repeat 2 ", "{", " b ", "}", " c"]
    );
}

/// A rule that turned no reading on gets 2.0.0's segments, and the reading
/// ends with the rule that turned it on, also when that rule unwinds.
#[test]
fn a_rule_that_asks_for_no_body_sees_2_0_0_segments_14108() {
    let command = "a; repeat 2 { b }; f() {c}; trap 'd' EXIT";
    let whole = split_shell_segments_raw(command);
    let unwound = std::panic::catch_unwind(|| {
        read_as::<()>(Reading::Everything, || {
            std::panic::resume_unwind(Box::new(()))
        })
    });
    assert!(unwound.is_err());
    assert_eq!(with_bodies(command, whole.clone()), whole);
    assert_eq!(split_bodies(command, whole.clone()), whole);
}

/// A large command is read a second time only when it names a write or a
/// delete, so a large harmless one spends what it spent in 2.0.0.
#[test]
fn a_large_command_is_read_again_only_for_a_write_14108() {
    let read_again = |command: &str| in_bodies(command, || Some(())).is_some();
    let words = "word ".repeat(100_000);
    assert!(!read_again(&format!("for x in {words}; do echo $x; done")));
    assert!(!read_again(&format!("repeat 2 {{ echo {words} }}")));
    assert!(!read_again(&format!("rm -rf {words}")), "it holds no body");
    assert!(read_again(&format!("repeat 2 {{ tee f }}; echo {words}")));
    assert!(read_again("repeat 2 { echo a }"));
    assert!(read_again("bash -c 're\"peat\" 2 tee f'"));
    assert!(!read_again("git status && cargo check -p x"));
}

/// `do`, `then` and `else` alone make a command one that may hold a body; the
/// size limit binds it as it binds the others.
#[test]
fn a_large_command_with_do_is_read_again_only_for_a_write_14108() {
    let read_again = |command: &str| in_bodies(command, || Some(())).is_some();
    let words = "word ".repeat(100_000);
    for word in ["do", "then", "else"] {
        assert!(read_again(&format!("echo {word} a")), "{word}");
        assert!(!read_again(&format!("echo {word} {words}")), "{word}");
        assert!(read_again(&format!("echo {word} tee f {words}")), "{word}");
    }
    assert!(!read_again("echo done redo athens elsewhere"));
}

/// Scanning a megabyte of bodies stays within a budget linear in its length.
#[test]
fn a_megabyte_of_bodies_is_scanned_in_linear_work_14108() {
    let scanned = std::thread::spawn(|| {
        let command = "repeat 2 { echo a; }; ".repeat(50_000);
        let segments = split_shell_segments_raw(&command);
        let count = segments.len();
        crate::commands::pm_guard_work_budget::open(4 * command.len() as u64);
        read_as(Reading::Everything, || with_bodies(&command, segments)).len() > count
    });
    assert!(scanned.join().expect("the scan stays within its budget"));
}
