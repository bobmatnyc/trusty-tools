//! Tests for [`super`] (#14108).

use serde_json::json;

use super::{Reading, judge, met_unread, readings, spelled, unreadable};

fn commands(readings: &[Reading<'_>]) -> Vec<String> {
    readings
        .iter()
        .map(|r| r.payload["tool_input"]["command"].as_str().unwrap_or(""))
        .map(|c| c.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn a_call_is_read_as_written_first() {
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": "> out prog a"}});
    let found = readings(&payload);
    assert_eq!(commands(&found), ["> out prog a", "prog a > out"]);
    assert!(found[0].is_as_written() && !found[1].is_as_written());
    // While the second is judged there is no third.
    let _on = found[1].enter();
    assert_eq!(readings(&found[1].payload).len(), 1);
}

#[test]
fn an_ordered_command_and_another_tool_have_one_reading() {
    for payload in [
        json!({"tool_name": "Bash", "tool_input": {"command": "prog a > out"}}),
        json!({"tool_name": "Read", "tool_input": {"command": "> out prog a"}}),
        json!({"tool_name": "Bash", "tool_input": {"command": "prog 'a > out"}}),
    ] {
        assert_eq!(readings(&payload).len(), 1, "{payload}");
    }
}

#[test]
fn a_named_coprocess_has_a_reading_for_each_shell() {
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": "coproc M { prog b; }"}});
    assert_eq!(
        commands(&readings(&payload)),
        ["coproc M { prog b; }", "M { prog b; }", "{ prog b; }"]
    );
}

/// A string is rewritten only while another reading is in force, and only for a
/// carrier that hands it to a shell.
#[test]
fn a_string_a_shell_runs_is_read_again() {
    let inner = || "> out prog a".to_owned();
    assert_eq!(spelled("bash", inner()), inner());
    let seen = judge("bash -c '> out prog a'", |_| {
        let text = spelled("bash", inner());
        (text != inner()).then_some((text, spelled("xargs", inner())))
    });
    let (shell, xargs) = seen.expect("a second reading");
    assert_eq!(shell.trim(), "prog a > out");
    assert_eq!(xargs, inner());
}

#[test]
fn a_command_with_no_plain_form_is_unreadable() {
    assert!(unreadable("prog 'a > out"));
    assert!(!unreadable("prog 'a"), "nothing here can hide a program");
    assert!(!unreadable("prog a > out"));
    assert!(unreadable("f ( ) { prog 'a; }"));
    assert!(!unreadable("f ( ) { prog a; }"));
    assert!(!unreadable("echo 'f ( ) {'"));
    // Every sign of another form counts, not only a redirection.
    for sign in ["a+=1", "a[0]=1", "a=(1)", "-", "=x"] {
        assert!(unreadable(&format!("{sign} prog\nprog 'a")), "{sign}");
        assert!(!unreadable(&format!("{sign} prog\nprog 'a'")), "{sign}");
    }
}

/// The outer words of these stay as written; the string `eval` joins does not.
#[test]
fn the_words_of_eval_are_read_again_without_a_quote() {
    for command in [
        "eval coproc prog a",
        "eval a+=1 prog a",
        "eval - prog a",
        "eval =prog a",
    ] {
        let payload = json!({"tool_name": "Bash", "tool_input": {"command": command}});
        assert!(readings(&payload).len() > 1, "{command}");
    }
    let payload = json!({"tool_name": "Bash", "tool_input": {"command": "eval prog a"}});
    assert_eq!(readings(&payload).len(), 1);
}

/// What a rule could not read is known behind the rules, once.
#[test]
fn a_string_with_no_plain_form_is_remembered() {
    let open = "> out prog 'a";
    let judged = |carrier: &str| {
        let _ = judge("trap '> out prog a' EXIT", |_| {
            let _ = spelled(carrier, open.to_owned());
            None::<()>
        });
        met_unread()
    };
    assert!(judged("trap"));
    assert!(!met_unread(), "the call before it took it");
    // A search in text, and a program that splits words without a shell.
    assert!(!judged("") && !judged("xargs"));
    // As written, no form is in force.
    let _ = spelled("trap", open.to_owned());
    assert!(!met_unread());
}
