//! Unit tests for the body scanner (#14108).

use super::super::body_reading::{in_bodies, in_groups, in_operands, read_as};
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

/// An empty parameter list opens a body however many blanks it holds.
#[test]
fn a_function_head_with_any_blanks_is_a_body_14108() {
    for blanks in ["", " ", "  ", "   ", "\t", " \t"] {
        for command in [
            format!("f({blanks}) a b; f"),
            format!("f ({blanks}) a b; f"),
        ] {
            assert!(in_bodies(&command, || Some(())).is_some(), "{command:?}");
            let bodies = added(&command, split_shell_segments_raw(&command));
            assert!(bodies.contains(&"a b"), "{command:?}: {bodies:?}");
        }
    }
    assert!(in_bodies("f (a) b", || Some(())).is_none());
}

/// A large command with a subshell is read again when it names a program the
/// rules refuse; one with a `$( … )` alone never is.
#[test]
fn a_large_command_with_a_subshell_is_read_again_for_a_refused_program_14108() {
    let read_again = |command: &str| in_groups(command, || Some(())).is_some();
    let words = "word ".repeat(100_000);
    assert!(read_again("(a)"));
    assert!(!read_again("echo $(a)"));
    assert!(!read_again(&format!("(echo {words})")));
    for word in ["make", "pytest", "rm"] {
        assert!(read_again(&format!("({word} a); echo {words}")), "{word}");
    }
}

/// Only [`Reading::Groups`] cuts around a subshell, and a pattern, a list or
/// arithmetic is none.
#[test]
fn a_subshell_is_cut_open_in_its_own_reading_14108() {
    let groups = |command| {
        let segments = split_shell_segments_raw(command);
        read_as(Reading::Groups, || with_bodies(command, segments))
    };
    for command in ["(a b)", "repeat 2 (a b)", "( (a b) )", "((a b); c)"] {
        assert!(groups(command).contains(&"a b"), "{command}");
        let bodies = added(command, split_shell_segments_raw(command));
        assert!(!bodies.contains(&"a b"), "{command}");
    }
    for command in [
        "x=(a b)",
        "((a b))",
        "for x (a b) c",
        "case x in (a b) c;; esac",
        "ls (a b)",
    ] {
        assert!(!groups(command).contains(&"a b"), "{command}");
    }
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

/// The two further readings run only for a brace that may be an argument, so
/// an ordinary body with many writes spends what it spent before.
#[test]
fn only_a_brace_that_may_be_an_argument_is_read_again_14108() {
    let read_again = |command: &str| in_operands(command, || Some(())).is_some();
    for command in [
        "f() { a; }",
        "f() {\n  a {b,c} ${x} {}\n}\nf",
        "repeat 2 { a; }; { b; }",
        "{ a; }; if b; then c; fi",
        "function f { find . -exec a {} \\; ; }",
        "if a; then b; fi",
    ] {
        assert!(!read_again(command), "{command}");
    }
    for command in [
        "f() { a } b; }",
        "f() { a x} b; }",
        "f() { a \"x;\" } b; }",
        "f() { a \"x; \"} b; }",
        "f() { a \"x;}y\"} b; }",
        "f() { a x\\; } b; }",
        "f() { a \\\n } b; }",
        "f() { a >& } b; }",
        "f() { a >| } b; }",
        "f() { a &> } b; }",
        "f() { a $(x;) } b; }",
        "f() { a \"{\"} b; }",
        "f() { a \\{} b; }",
        "f() { a ${x:-{}} b; }",
        "f() { a {x<y} b; }",
        "f() { a }",
        "if a { b; then c; fi",
        "i\\f a { b; then c; fi",
        "unless 2 { a { b; }",
        "f() { eval $'a \\x7d b'; }",
        "bash -c 'f() { a } b; }'",
    ] {
        assert!(read_again(command), "{command}");
    }
}

/// #14108: each brace read as an argument leaves the words after it with the
/// command before it, beside the pieces of the default reading.
#[test]
fn a_brace_argument_keeps_its_command_whole_14108() {
    for (command, whole) in [
        ("f() { a } b; }", " a } b"),
        ("f() { a x} b; }", " a x} b"),
        ("if a { b; then c; fi", "if a { b"),
        ("if [[ x ]] { a } { b }", " a } { b }"),
    ] {
        let segments = split_shell_segments_raw(command);
        let default = added(command, segments.clone());
        let all = read_as(Reading::Operands, || with_bodies(command, segments));
        assert!(all.contains(&whole), "{command}: {all:?}");
        assert!(default.iter().all(|piece| all.contains(piece)), "{command}");
    }
}

/// The four readings of a megabyte of braces take work linear in its length.
#[test]
fn a_megabyte_of_brace_arguments_is_scanned_in_linear_work_14108() {
    for unit in ["} ", "{ ", "f() { a } b; }; ", "if a { b; then c; fi; "] {
        let scanned = std::thread::spawn(move || {
            let command = unit.repeat((1 << 20) / unit.len());
            let segments = split_shell_segments_raw(&command);
            crate::commands::pm_guard_work_budget::open(7 * command.len() as u64);
            let all = read_as(Reading::UnreadOperands, || with_bodies(&command, segments));
            let text: usize = all.iter().map(|piece| piece.len()).sum();
            // The segment, and at most one copy of it for each of six readings.
            assert!(text <= 7 * command.len(), "{unit}: {text}");
        });
        assert!(scanned.join().is_ok(), "{unit}");
    }
}

/// A command [`in_operands`] leaves out is cut alike in every reading, over
/// generated text: skipping the further readings hides nothing.
#[test]
fn a_command_not_read_again_is_cut_alike_in_every_reading_14108() {
    const PARTS: &[&str] = &[
        "a",
        ",",
        "..",
        "a ",
        " ",
        "}",
        " }",
        "} ",
        "; }",
        "{",
        " {",
        "{ ",
        "f() { ",
        "; ",
        "\n",
        "\"",
        "'",
        "\\",
        "\\\n",
        "(",
        ")",
        "$(",
        "${",
        "`",
        "<",
        ">",
        "&",
        "|",
        "#",
        "[[ ",
        " ]]",
        "if ",
        "; then ",
        "; fi",
        "repeat 2 ",
        "for x (a) ",
        "case a in ",
        "always",
        "else ",
        "((",
        "))",
    ];
    let mut seed = 14108u64;
    let mut next = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    let (mut skipped, mut wrong) = (0, Vec::new());
    for _ in 0..300_000 {
        let count = 2 + next(8);
        let command: String = (0..count).map(|_| PARTS[next(PARTS.len())]).collect();
        // A small command with a brace is always worth a second reading.
        let bodies = in_bodies(&command, || Some(())).is_some();
        if !bodies || in_operands(&command, || Some(())).is_some() {
            continue;
        }
        skipped += 1;
        let read = |braces| {
            let Cuts { bodies, opened, .. } = cuts(&command, braces);
            (bodies, opened)
        };
        let default = read(Braces::default());
        if OPERANDS.iter().any(|&braces| read(braces) != default) {
            wrong.push(command);
        }
    }
    assert!(skipped > 10_000, "{skipped}");
    wrong.sort_by_key(|command| (command.len(), command.clone()));
    wrong.dedup();
    wrong.truncate(40);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The subshells of `command`, as text.
fn listed(command: &str) -> Vec<&str> {
    let found = read_as(Reading::Groups, || subshells(command));
    found
        .iter()
        .map(|&(from, to)| &command[from..=to])
        .collect()
}

/// A subshell is listed from its `(` to its own `)`, whatever `)` stands
/// between them.
#[test]
fn a_subshell_is_listed_to_its_own_end_14108() {
    for (command, want) in [
        ("(a; b) c", vec!["(a; b)"]),
        ("(a; (b); c)", vec!["(a; (b); c)", "(b)"]),
        ("((a); b)", vec!["((a); b)", "(a)"]),
        ("f() (a); repeat 2 (b)", vec!["(a)", "(b)"]),
        (
            "(case x in a) b;; (c|d) e;; esac)",
            vec!["(case x in a) b;; (c|d) e;; esac)"],
        ),
        ("(a \")\"; b $(c) '(')", vec!["(a \")\"; b $(c) '(')"]),
        ("a=(b) c; (( 1 )); [[ (d) ]]", vec![]),
    ] {
        assert_eq!(listed(command), want, "{command}");
    }
    assert!(read_as(Reading::Bodies, || subshells("(a)")).is_empty());
}

/// Fail-open check (#14108): with a bracket left over the ends are unknown.
#[test]
fn a_subshell_with_no_known_end_is_not_listed_14108() {
    for command in ["(a; b", "((a); b", "(a); b)", "(a; case x { b) c;; }; d)"] {
        assert!(listed(command).is_empty(), "{command}");
    }
}

/// The `)` of a subshell parts a here-document from its operator; what the
/// shell reads as data is no command then. A body the shell expands is one.
#[test]
fn a_body_behind_a_closed_subshell_is_data_14108() {
    let judged = |command: &str| {
        let raws = split_shell_segments_raw(command);
        let pieces = read_as(Reading::Groups, || with_bodies(command, raws.clone()));
        // The segments as written are judged beside their pieces.
        assert!(raws.iter().all(|raw| pieces.contains(raw)), "{command}");
        let mut pieces = pieces.into_iter().filter(|piece| !raws.contains(piece));
        pieces.any(|piece| piece.contains("prog"))
    };
    assert!(!judged("(cat <<'EOF')\n$(prog)\nEOF\necho a"));
    assert!(judged("(cat <<EOF)\n$(prog)\nEOF\necho a"));
    assert!(judged("(cat <<'EOF'; prog)\ntext\nEOF"));
}
