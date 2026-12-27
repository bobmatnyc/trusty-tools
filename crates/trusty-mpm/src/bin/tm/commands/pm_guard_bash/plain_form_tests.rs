//! Tests for [`super::plain_form`] (#14108).

use super::{Form, Unread, plain_form};

/// The plain form of `command`, blanks folded. A `\`-newline between two words
/// is a blank too.
fn plain(command: &str, form: Form) -> String {
    let text = plain_form(command, form)
        .unwrap_or_else(|_| panic!("unread: {command:?}"))
        .unwrap_or_else(|| command.to_owned());
    let text = text.replace("\\\n", " ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn redirections_go_behind_the_words_of_their_command() {
    for (command, want) in [
        ("> out prog a b", "prog a b > out"),
        ("A=1 2> err prog a", "A=1 prog a 2> err"),
        ("prog > out a", "prog a > out"),
        ("{fd}> out prog a", "prog a {fd}> out"),
        ("&> out prog a", "prog a &> out"),
        ("<<< text prog a", "prog a <<< text"),
        ("x; > out prog a && y", "x; prog a > out && y"),
        ("if > out prog a; then y; fi", "if prog a > out; then y; fi"),
        ("( > out prog a )", "( prog a > out )"),
        ("> out ( prog a )", "( prog a ) > out"),
        ("> out { prog a; }", "> out ; { prog a; }"),
        ("x $( > out prog a )", "x $( prog a > out )"),
        ("x \"$( > out prog a )\"", "x \"$( prog a > out )\""),
        ("x `> out prog a`", "x $( prog a > out)"),
        (
            "case x in y) > out prog a;; esac",
            "case x in y) prog a > out;; esac",
        ),
        (
            "case x in y) > out prog a; esac",
            "case x in y) prog a > out; esac",
        ),
        ("<<EOF prog a\nx\nEOF\ny", "prog a <<EOF x EOF y"),
        (
            "bash <<EOF\n> out prog a\nEOF",
            "bash <<EOF prog a > out EOF",
        ),
    ] {
        assert_eq!(plain(command, Form::Plain), want, "{command:?}");
    }
}

#[test]
fn an_ordered_command_and_quoted_text_stay_as_written() {
    for command in [
        "prog a > out 2>&1",
        "x=1 prog > out",
        "echo '> out prog'",
        "echo \"> out prog\"",
        "cat <<'EOF'\n> out prog a\nEOF",
        "(( a > b )) && x",
        "[[ a > b ]] && x",
        "echo $((1 << 3))",
        "a=(1 2)",
        "for f in a b; do prog $f > out; done",
        "while read -r a; do x; done < <(prog)",
        "f() { prog > out; }; f",
    ] {
        assert_eq!(plain_form(command, Form::Plain), Ok(None), "{command:?}");
    }
}

/// The text of a comment, whatever it holds, changes no word around it.
#[test]
fn a_comment_is_no_part_of_a_command() {
    for (command, want) in [
        ("# it's\nprog b\n# it's", "prog b"),
        ("# a $(\nprog b\n# b )", "prog b"),
        ("# a <<EOF\nprog b\nEOF", "prog b EOF"),
        ("# a \\\nprog b", "prog b"),
        ("x # it's\nprog b", "x prog b"),
        ("x | # it's\nprog b", "x | prog b"),
        ("x $( # it's\nprog b\n)", "x $( prog b )"),
        ("a=(1 # it's\n2)", "a=(1 2)"),
        (
            "case x in # it's\ny) prog b;; esac",
            "case x in y) prog b;; esac",
        ),
        ("prog a#b $# ${#c} '# d'", "prog a#b $# ${#c} '# d'"),
    ] {
        assert_eq!(plain(command, Form::Plain), want, "{command:?}");
    }
}

/// The two shells read a word behind `coproc` two ways, so there are two forms.
#[test]
fn a_coprocess_is_read_as_the_command_it_runs() {
    for (command, plain_want, named_want) in [
        ("coproc prog b", "prog b", "prog b"),
        ("coproc { prog b; }", "{ prog b; }", "{ prog b; }"),
        ("coproc M { prog b; }", "M { prog b; }", "{ prog b; }"),
        ("coproc M (prog b)", "M (prog b)", "(prog b)"),
        (
            "x; coproc M while y; do prog b; done",
            "x; M while y; do prog b; done",
            "x; while y; do prog b; done",
        ),
        // A word in front of `coproc` stays a word of its own.
        (
            "time coproc M { prog b; }",
            "time M { prog b; }",
            "time { prog b; }",
        ),
        ("! coproc M { prog b; }", "! M { prog b; }", "! { prog b; }"),
        ("time coproc M (prog b)", "time M (prog b)", "time (prog b)"),
        (
            "coproc if y; then x; fi",
            "if y; then x; fi",
            "if y; then x; fi",
        ),
        (
            "echo coproc M { a",
            "echo coproc M { a",
            "echo coproc M { a",
        ),
    ] {
        assert_eq!(plain(command, Form::Plain), plain_want, "{command:?}");
        assert_eq!(plain(command, Form::Named), named_want, "{command:?}");
    }
}

/// The rules know `NAME=value` in front of a program and no other assignment.
#[test]
fn words_in_front_of_a_program_do_not_hide_it() {
    for (command, want) in [
        ("a+=1 prog b", "a+=1 ; prog b"),
        ("a[0]=1 prog b", "a[0]=1 ; prog b"),
        ("a=(1 2) prog b", "a=(1 2) ; prog b"),
        ("a=() prog b", "a=() ; prog b"),
        ("- prog b", "prog b"),
    ] {
        assert_eq!(plain(command, Form::Plain), want, "{command:?}");
    }
}

/// A rule that knows a function head by its `()` knows each spelling of it.
#[test]
fn an_empty_parameter_list_is_read_with_any_blanks() {
    for blanks in [" ", "  ", "\t", " \t ", "\\\n", " \\\n "] {
        for (command, want) in [
            ("f(@) { prog b; }", "f() { prog b; }"),
            ("f (@) { prog b; }", "f () { prog b; }"),
            ("f(@){ prog b; }", "f(){ prog b; }"),
            ("f (@) (prog b)", "f () (prog b)"),
            ("f(@) prog b; f", "f() prog b; f"),
            ("function f (@) { prog b; }", "function f () { prog b; }"),
            ("x; f(@) > out prog b", "x; f() prog b > out"),
        ] {
            let command = command.replace('@', blanks);
            assert_eq!(plain(&command, Form::Plain), want, "{command:?}");
        }
    }
    for command in ["echo '( )'", "x=\"( )\"", "f () { prog b; }", "( prog b )"] {
        assert_eq!(plain_form(command, Form::Plain), Ok(None), "{command:?}");
    }
}

#[test]
fn text_that_does_not_close_is_unread() {
    let deep = format!("{}x > out{}", "$(".repeat(100), ")".repeat(100));
    for command in [
        "prog 'a > out",
        "prog \"a > out",
        "x $( prog > out",
        "[[ a > b",
        "case x in y) prog > out",
        "cat <<$X\nx",
        ">! a b",
        deep.as_str(),
    ] {
        assert_eq!(plain_form(command, Form::Plain), Err(Unread), "{command:?}");
    }
}

/// A here-document whose text goes to a program as data may hold any prose; one
/// a shell runs may not.
#[test]
fn a_commit_message_is_not_shell_text() {
    let message = "git commit -m \"$(cat <<'EOF'\nit's > fine\nEOF\n)\"";
    assert_eq!(plain_form(message, Form::Plain), Ok(None));
    let script = "bash -c \"$(cat <<'EOF'\nit's > open\nEOF\n)\"";
    assert_eq!(plain_form(script, Form::Plain), Err(Unread));
}

/// Each row holds one sign of a second form and no other.
#[test]
fn every_sign_of_another_form_starts_the_scan() {
    for (command, want) in [
        ("-\tprog b", "prog b"),
        ("- \\\nprog b", "prog b"),
        ("-\\\n prog b", "prog b"),
        ("'-' prog b", "prog b"),
        ("\\- prog b", "prog b"),
        ("co\\\nproc prog b", "prog b"),
        ("=prog b", "prog b"),
        ("=\"prog\" b", "\"prog\" b"),
        ("=\\\nprog b", "prog b"),
        ("env =prog b", "env prog b"),
        (">>& out prog b", "prog b >>& out"),
        (">>&| out prog b", "prog b >>&| out"),
        (">>&! out prog b", "prog b >>&! out"),
    ] {
        assert_eq!(plain(command, Form::Plain), want, "{command:?}");
    }
    for command in [
        "[ a = b ]",
        "[[ a == b ]]",
        "prog --a=b -c",
        "== b",
        "= b",
        "prog a-\\\nb",
        "echo '=prog'",
    ] {
        assert_eq!(plain_form(command, Form::Plain), Ok(None), "{command:?}");
    }
}

/// zsh's modifiers may stand in front of the dash; after a program it is a word.
#[test]
fn the_dash_is_dropped_behind_other_modifiers() {
    for (command, want) in [
        ("noglob - prog b", "noglob prog b"),
        ("noglob - - prog b", "noglob prog b"),
        ("'noglob' > out - prog b", "'noglob' prog b > out"),
        ("exec -a n - prog b", "exec -a n prog b"),
        ("noglob exec - prog b", "noglob exec prog b"),
        ("prog - b", "prog - b"),
        ("noglob prog - b", "noglob prog - b"),
        ("command - prog", "command - prog"),
    ] {
        assert_eq!(plain(command, Form::Plain), want, "{command:?}");
    }
}

/// bash takes any word as a coprocess's name, with any blanks behind it.
#[test]
fn a_coprocess_name_is_read_with_any_blanks() {
    for (command, want) in [
        ("coproc M \\\n{ prog b; }", "{ prog b; }"),
        ("coproc M\t(prog b)", "(prog b)"),
        ("coproc 'M' { prog b; }", "{ prog b; }"),
        ("coproc $n { prog b; }", "{ prog b; }"),
        ("coproc prog b", "prog b"),
        ("coproc prog", "prog"),
        ("coproc f() { prog b; }", "f() { prog b; }"),
    ] {
        assert_eq!(plain(command, Form::Named), want, "{command:?}");
    }
}

/// A command starts again behind the head of a compound command.
#[test]
fn a_command_starts_behind_a_compound_head() {
    for (command, want) in [
        ("repeat 2 coproc prog b", "repeat 2 prog b"),
        ("repeat 2 { - prog b; }", "repeat 2 { prog b; }"),
        ("for ((;;)) { coproc prog b; }", "for ((;;)) { prog b; }"),
        ("{ x; } always { - prog b; }", "{ x; } always { prog b; }"),
        ("{ x } always { - prog b; }", "{ x } always { prog b; }"),
        ("if [[ a ]] { - prog b; }", "if [[ a ]] { prog b; }"),
        ("if (x) { - prog b; }", "if (x) { prog b; }"),
        ("for x (a b) - prog b", "for x (a b) prog b"),
        (
            "foreach x (a b) { - prog b; }",
            "foreach x (a b) { prog b; }",
        ),
        ("for x (a b) (> out prog b)", "for x (a b) ( prog b > out)"),
        ("function f g { - prog b; }", "function f g { prog b; }"),
        ("() { - prog b; }", "() { prog b; }"),
    ] {
        assert_eq!(plain(command, Form::Plain), want, "{command:?}");
    }
    // Arguments: no command starts behind them.
    for command in ["echo { a", "prog a - b", "for x in (a) - b; do y; done"] {
        assert_eq!(plain_form(command, Form::Plain), Ok(None), "{command:?}");
    }
}

/// The body of a here-document starts at the next newline the shell reads as
/// one, also inside another construct; one in `$( … )` is not it.
#[test]
fn a_waiting_body_is_taken_where_the_shell_takes_it() {
    for (command, want) in [
        (
            "x <<'E'; case a in\nit's\nE\na) > out prog b;; esac",
            "x <<'E'; case a in it's E a) prog b > out;; esac",
        ),
        (
            "x <<'E'; case a\nit's\nE\nin a) > out prog b;; esac",
            "x <<'E'; case a it's E in a) prog b > out;; esac",
        ),
        (
            "x <<'E'; [[ a &&\nit's\nE\nb ]]; > out prog b",
            "x <<'E'; [[ a && it's E b ]]; prog b > out",
        ),
        (
            "x <<'E' $(\ny\n)\nit's\nE\n> out prog b",
            "x $( y ) <<'E' it's E prog b > out",
        ),
        (
            "x <<'E' \"a\nb\"\nit's\nE\n> out prog b",
            "x \"a b\" <<'E' it's E prog b > out",
        ),
    ] {
        assert_eq!(plain(command, Form::Plain), want, "{command:?}");
    }
    // The shells differ here.
    assert_eq!(
        plain_form("x <<E; a=(1\nb\nE\n2)", Form::Plain),
        Err(Unread)
    );
}
