//! #12361 C1 as a class: the body of a quoted here-document that `cat`
//! writes never changes the verdict, whatever way the destination variable
//! got its value.
//!
//! Why: two rounds each fixed one destination spelling (round A an unassigned
//! `$S`, round B a literal `S=/tmp/x`) and the next spelling, `S=$(mktemp -d)`,
//! was still refused by GP-016 (secret-file-copy) on tm 1.16.1, because the
//! copy rule read the `json.dump([{k:r[k] …` body as argv.
//! What: one table of destination spellings, each run under every quoted
//! delimiter form (`<<'EOF'`, `<<"EOF"`, `<<\EOF` and the `<<-` form of each)
//! with the `json.dump` body and with a plain body. Each row names its
//! expected verdict and why. The verdict is the guard's Bash bands
//! ([`super::refusal`]) plus the #12322 unresolvable-destination rule
//! ([`opaque_dest`]); the trust-anchor floor (GP-006) is not composed here, so
//! its cwd-dependent verdict stays in the hook-level test. Beside the table:
//! the deny rows the class must not open, and the fail-closed error arms.
//! Test: itself; hook-level verdict in
//! `pm_guard_allows_a_mktemp_dest_quoted_heredoc_12361`.

use super::*;
use crate::commands::pm_guard_bash::opaque_dest;

/// The body reported on #12361: its `[{k:r[k] …` shape read as a secret path.
const JSON_BODY: &str =
    "import json\njson.dump([{k:r[k] for k in r} for r in rows], open(out, \"w\"))";

/// A body no rule reads as anything.
const PLAIN_BODY: &str = "print('hello')";

/// The quoted delimiter forms: the operator, and whether it is a `<<-` form
/// (body and terminator tab-indented).
const DELIMITERS: &[(&str, bool)] = &[
    ("<<'EOF'", false),
    ("<<\"EOF\"", false),
    ("<<\\EOF", false),
    ("<<-'EOF'", true),
    ("<<-\"EOF\"", true),
    ("<<-\\EOF", true),
];

/// What a row expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    /// Allowed with either body: the body changes nothing.
    Allow,
    /// Denied with either body, for a reason the body plays no part in.
    Deny,
    /// The destination does not resolve in the shell that expands it, so the
    /// right verdict is DENY. The `json.dump` body is denied (GP-016 keeps its
    /// body scan). The plain-body control is the #12322 rule's to refuse and
    /// is not asserted here: see the report on #12361.
    DenyUnresolved,
}

/// One destination spelling: a name, the text before `cat`, the destination
/// word, the expected verdict and the one-line reason.
struct Row {
    name: &'static str,
    prefix: &'static str,
    dest: &'static str,
    want: Want,
    why: &'static str,
}

/// The command for `row` under one delimiter form with `body`.
fn command(prefix: &str, dest: &str, op: &str, dash: bool, body: &str) -> String {
    let indent = if dash { "\t" } else { "" };
    let body: Vec<String> = body.lines().map(|l| format!("{indent}{l}")).collect();
    format!(
        "{prefix}cat > {dest} {op}\n{}\n{indent}EOF",
        body.join("\n")
    )
}

/// The verdict this table judges: the Bash bands, then the #12322 rule.
fn verdict(command: &str) -> Option<String> {
    refusal(command).or_else(|| opaque_dest(command))
}

/// The destination spellings. Rows marked "pin" passed before the C1 class
/// fix (rounds A and B); the rest are the class the fix closes.
const ROWS: &[Row] = &[
    Row {
        name: "unassigned",
        prefix: "",
        dest: "\"$S/scan.py\"",
        want: Want::Deny,
        why: "$S is never set in this shell, so #12322 refuses the destination (pin)",
    },
    Row {
        name: "literal_semicolon",
        prefix: "S=/tmp/x; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "a literal temp directory; scan.py is not secret-shaped (pin, round B)",
    },
    Row {
        name: "literal_newline",
        prefix: "S=/tmp/x/\n",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "the same, ended by a newline (pin, round B)",
    },
    Row {
        name: "literal_brace",
        prefix: "S=/tmp/x; ",
        dest: "\"${S}/scan.py\"",
        want: Want::Allow,
        why: "${S} is $S (pin, round B)",
    },
    Row {
        name: "literal_export",
        prefix: "export S=/tmp/x\n",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "export assigns S in this shell (pin, round B)",
    },
    Row {
        name: "literal_private_tmp",
        prefix: "S=/private/tmp/x; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "/private/tmp is a temp root, judged lexically on every OS",
    },
    Row {
        name: "literal_declare",
        prefix: "declare S=/tmp/x; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "declare with no option assigns a global S at top level",
    },
    Row {
        name: "mktemp_semicolon",
        prefix: "S=$(mktemp -d); ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "mktemp -d makes a fresh directory under $TMPDIR (the reported command)",
    },
    Row {
        name: "mktemp_dquoted",
        prefix: "S=\"$(mktemp -d)\"; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "double quotes around the substitution change nothing",
    },
    Row {
        name: "mktemp_backtick",
        prefix: "S=`mktemp -d`; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "a backtick substitution is the same mktemp call",
    },
    Row {
        name: "mktemp_t_template",
        prefix: "S=$(mktemp -d -t x); ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "-t puts the directory under $TMPDIR too",
    },
    Row {
        name: "mktemp_brace",
        prefix: "S=$(mktemp -d); ",
        dest: "\"${S}/scan.py\"",
        want: Want::Allow,
        why: "${S} is $S",
    },
    Row {
        name: "mktemp_and_and",
        prefix: "S=$(mktemp -d) && ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "&& runs cat only once S is set",
    },
    Row {
        name: "mktemp_newline",
        prefix: "S=$(mktemp -d)\n",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "a newline ends the assignment like ;",
    },
    Row {
        name: "mktemp_export",
        prefix: "export S=$(mktemp -d); ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "export assigns S in this shell",
    },
    Row {
        name: "mktemp_declare",
        prefix: "declare S=$(mktemp -d); ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "declare with no option assigns a global S at top level",
    },
    Row {
        name: "mktemp_single_quoted_dest",
        prefix: "S=$(mktemp -d); ",
        dest: "'$S/scan.py'",
        want: Want::Allow,
        why: "single quotes make `$S/scan.py` a literal relative name, not secret-shaped",
    },
    // #12361 critic round 3: a quoted value of literal path bytes expands to
    // exactly the unquoted value.
    Row {
        name: "quoted_literal_double",
        prefix: "S=\"/tmp/x\"; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "\"/tmp/x\" expands to /tmp/x",
    },
    Row {
        name: "quoted_literal_single",
        prefix: "S='/tmp/x'; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "'/tmp/x' is /tmp/x",
    },
    Row {
        name: "quoted_literal_private_tmp",
        prefix: "S=\"/private/tmp/x\"; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "\"/private/tmp/x\" expands to a temp-root path",
    },
    Row {
        name: "quoted_literal_export",
        prefix: "export S=\"/tmp/x\"; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "export with a quoted literal assigns /tmp/x in this shell",
    },
    Row {
        name: "quoted_literal_declare",
        prefix: "declare S=\"/tmp/x\"; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "declare with a quoted literal assigns a global /tmp/x",
    },
    Row {
        name: "mktemp_dquoted_suffix",
        prefix: "S=\"$(mktemp -d)/sub\"; ",
        dest: "\"$S/scan.py\"",
        want: Want::Deny,
        why: "#12322 refuses a mktemp value with a suffix, with either body",
    },
    Row {
        name: "mktemp_suffix",
        prefix: "S=$(mktemp -d)/sub; ",
        dest: "\"$S/scan.py\"",
        want: Want::Deny,
        why: "#12322 refuses a mktemp value with a suffix, with either body",
    },
    Row {
        name: "quoted_substitution_suffix",
        prefix: "S=\"/tmp/x/$(basename y)\"; ",
        dest: "\"$S/scan.py\"",
        want: Want::Deny,
        why: "a substitution inside the quotes is not literal: no grant; #12322 refuses it",
    },
    Row {
        name: "quoted_parameter",
        prefix: "S=\"/tmp/$USER\"; ",
        dest: "\"$S/scan.py\"",
        want: Want::Allow,
        why: "allowed with both bodies, not by the grant",
    },
    Row {
        name: "mktemp_local",
        prefix: "local S=$(mktemp -d); ",
        dest: "\"$S/scan.py\"",
        want: Want::DenyUnresolved,
        why: "local outside a function fails, so $S is not set by this command",
    },
    Row {
        name: "mktemp_plus_equals",
        prefix: "S+=$(mktemp -d); ",
        dest: "\"$S/scan.py\"",
        want: Want::DenyUnresolved,
        why: "+= appends to whatever $S held from the environment",
    },
    Row {
        name: "literal_plus_equals",
        prefix: "S+=/tmp/x; ",
        dest: "\"$S/scan.py\"",
        want: Want::DenyUnresolved,
        why: "+= appends to whatever $S held from the environment",
    },
    Row {
        name: "mktemp_env_prefix",
        prefix: "env S=$(mktemp -d) ",
        dest: "\"$S/scan.py\"",
        want: Want::DenyUnresolved,
        why: "env sets S for cat only; the redirect expands the caller's unset $S",
    },
];

/// 🔴 REGRESSION (#12361 C1, class): for every destination spelling and
/// every quoted delimiter form, the `json.dump` body gets the verdict the
/// plain body gets, and that verdict is the row's.
///
/// Why: round A pinned `$S`, round B pinned `S=/tmp/x`; `S=$(mktemp -d)` was
/// the next spelling and was refused. A row per spelling, crossed with every
/// delimiter form, is what makes the next spelling visible.
/// What: see the module doc. Failures are collected by row name and form, so
/// one run lists every row the guard gets wrong.
/// Test: itself.
#[test]
fn guard_12361_a_quoted_body_never_changes_the_verdict_class() {
    let mut failures = Vec::new();
    for row in ROWS {
        for (op, dash) in DELIMITERS {
            let json = command(row.prefix, row.dest, op, *dash, JSON_BODY);
            let plain = command(row.prefix, row.dest, op, *dash, PLAIN_BODY);
            let (json_v, plain_v) = (verdict(&json), verdict(&plain));
            let label = format!("{} {op}", row.name);
            let ok = match row.want {
                Want::Allow => {
                    json_v.is_none()
                        && plain_v.is_none()
                        && evaluate_secret_file_copy_command(&json, cwd()).is_none()
                }
                Want::Deny => json_v.is_some() && plain_v.is_some(),
                // GP-016 itself keeps its scan: the deny must not move.
                Want::DenyUnresolved => {
                    json_v.is_some() && evaluate_secret_file_copy_command(&json, cwd()).is_some()
                }
            };
            if !ok {
                failures.push(format!(
                    "{label}: want {:?} ({}); json={json_v:?} plain={plain_v:?}",
                    row.want, row.why
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} row(s) wrong:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// 🔴 BOUND (#12361 C1): the class grant opens no deny. A secret-shaped file
/// name under every assignment form that resolves, an unquoted body that runs
/// a credential read, and the issue's C2-C4 shapes all still refuse, with
/// either body.
/// Test: itself.
#[test]
fn guard_12361_secret_dest_and_live_body_still_refuse_class() {
    let resolving = [
        "S=/tmp/x; ",
        "S=$(mktemp -d); ",
        "S=\"$(mktemp -d)\"; ",
        "S=`mktemp -d`; ",
        "S=$(mktemp -d -t x); ",
        "S=$(mktemp -d) && ",
        "S=$(mktemp -d)\n",
        "export S=$(mktemp -d); ",
        "declare S=$(mktemp -d); ",
    ];
    let mut rows: Vec<String> = Vec::new();
    for body in [JSON_BODY, PLAIN_BODY] {
        rows.push(command("", ".env", "<<'EOF'", false, body));
        for prefix in resolving {
            for (op, dash) in DELIMITERS {
                rows.push(command(prefix, "\"$S/.env\"", op, *dash, body));
            }
            rows.push(command(prefix, "\"${S}/.env\"", "<<'EOF'", false, body));
        }
        rows.push(command(
            "S=$(mktemp -d); ",
            "\"$S/id_rsa\"",
            "<<'EOF'",
            false,
            body,
        ));
        rows.push(command(
            "S=$(mktemp -d); ",
            "\"$S/server.pem\"",
            "<<\\EOF",
            false,
            body,
        ));
        rows.push(command(
            "S=$(mktemp -d)\n",
            "\"$S\"/.env.local",
            "<<-'EOF'",
            true,
            body,
        ));
    }
    // An unquoted delimiter: the body is shell text and is still judged.
    for live in ["$(cat ~/.ssh/id_rsa)", "`cat ~/.ssh/id_rsa`", "$(cat .env)"] {
        for prefix in ["S=$(mktemp -d); ", "S=/tmp/x; "] {
            rows.push(command(prefix, "\"$S/scan.py\"", "<<EOF", false, live));
            rows.push(command(prefix, "\"$S/scan.py\"", "<<-EOF", true, live));
        }
    }
    rows.push("cat .env".to_string());
    let allowed: Vec<&String> = rows.iter().filter(|c| verdict(c).is_none()).collect();
    assert!(allowed.is_empty(), "bypass allowed: {allowed:#?}");
    // C4: the #8875 rule sits in the unified read entry point, not in the
    // bands `refusal` composes.
    let delete = "gh api -X DELETE repos/o/r/actions/secrets/K";
    let unified = crate::commands::pm_guard_secret_read::evaluate_secret_file_read(
        "Bash",
        Some(&serde_json::json!({ "command": delete })),
    );
    assert!(unified.is_some(), "bypass allowed: {delete}");
}

/// 🔴 FAIL-CLOSED ERROR ARMS (#12361 C1): a here-document the guard cannot
/// close, a destination it cannot resolve that is not a temp `mktemp` path, or
/// a `mktemp` it cannot trust keeps the copy rule's body scan, so the
/// `json.dump` body still refuses.
///
/// Rows: a non-`mktemp` substitution; a `mktemp` the guard cannot parse; a
/// parsed `mktemp` outside a temp root; a `mktemp` after the command sets
/// `TMPDIR` or `PATH`; an unclosed substitution; a variable the prefix never
/// assigns; a reassigned name. An unterminated quoted body gets no grant
/// either; its verdict is main's (allowed on 011b504374: bash writes the body
/// up to the end of input, and no rule reads it as a source), pinned so the
/// grant cannot change it.
/// Test: itself.
#[test]
fn guard_12361_an_unparsed_heredoc_or_unresolved_dest_keeps_the_scan() {
    let h = |prefix: &str, dest: &str| command(prefix, dest, "<<'EOF'", false, JSON_BODY);
    let unterminated = [
        format!("S=$(mktemp -d); cat > \"$S/scan.py\" <<'EOF'\n{JSON_BODY}"),
        format!("S=$(mktemp -d)\ncat > \"$S/scan.py\" <<'EOF'\n{JSON_BODY}\nEO"),
    ];
    for row in &unterminated {
        assert!(
            !body_written_to_a_file_or_variable_path(row),
            "grant applied: {row:?}"
        );
        assert_eq!(verdict(row), None, "main's verdict moved: {row:?}");
    }
    let rows = [
        h("S=$(dirname /tmp/x/y); ", "\"$S/scan.py\""),
        h("S=$(echo /tmp/x); ", "\"$S/scan.py\""),
        h("S=$(mktemp -d -p \"$D\"); ", "\"$S/scan.py\""),
        h("S=$(mktemp -d --bogus); ", "\"$S/scan.py\""),
        h(
            "S=$(mktemp -d -p /home/user/.claude); ",
            "\"$S/settings.json\"",
        ),
        h("S=$(mktemp -d XXXXXX); ", "\"$S/scan.py\""),
        h(
            "TMPDIR=/home/user/.claude; S=$(mktemp -d); ",
            "\"$S/scan.py\"",
        ),
        h("PATH=/tmp/evil; S=$(mktemp -d); ", "\"$S/scan.py\""),
        h("S=$(mktemp -d; ", "\"$S/scan.py\""),
        h("S=$(mktemp -d)x; ", "\"$S/scan.py\""),
        h("S=$(mktemp -d); ", "\"$T/scan.py\""),
        h(
            "S=$(mktemp -d); S=/home/user/.claude; ",
            "\"$S/settings.json\"",
        ),
        h("S=$(mktemp -d)$(id); ", "\"$S/scan.py\""),
    ];
    let mut wrong = Vec::new();
    for row in &rows {
        if body_written_to_a_file_or_variable_path(row) {
            wrong.push(format!("grant applied: {row:?}"));
        }
        if verdict(row).is_none() {
            wrong.push(format!("allowed: {row:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 🔴 INVARIANT (#12361 C1, critic round 3): for every row and every quoted
/// delimiter form, the `json.dump` body gets exactly the verdict the plain
/// body gets.
///
/// What: compares allow/deny, not reason text. `DenyUnresolved` rows are
/// left out: their plain-body verdict is the #12322 gap kept out of this
/// issue's scope (`local`, `+=`, `env`); the class test pins their deny.
/// Test: itself.
#[test]
fn guard_12361_json_body_verdict_equals_plain_body_verdict() {
    let mut differ = Vec::new();
    // #12361: excluded; the plain-body allow here is the #12322 rule's gap, out of scope
    for row in ROWS.iter().filter(|r| r.want != Want::DenyUnresolved) {
        for (op, dash) in DELIMITERS {
            let json = verdict(&command(row.prefix, row.dest, op, *dash, JSON_BODY));
            let plain = verdict(&command(row.prefix, row.dest, op, *dash, PLAIN_BODY));
            if json.is_some() != plain.is_some() {
                differ.push(format!("{} {op}: json={json:?} plain={plain:?}", row.name));
            }
        }
    }
    assert!(
        differ.is_empty(),
        "{} row(s) where the body changes the verdict:\n{}",
        differ.len(),
        differ.join("\n")
    );
}

/// 🔴 BOUND (#12361 critic round 3): a quoted literal value opens no deny. A
/// secret-shaped name after `S="/tmp/x"` or `S='/tmp/x'` refuses with either
/// body, and an unquoted body after `S="/tmp/x"` is still judged.
/// Test: itself.
#[test]
fn guard_12361_quoted_literal_value_keeps_the_deny_bounds() {
    let mut rows = Vec::new();
    for body in [JSON_BODY, PLAIN_BODY] {
        for (op, dash) in DELIMITERS {
            rows.push(command("S=\"/tmp/x\"; ", "\"$S/.env\"", op, *dash, body));
            rows.push(command("S='/tmp/x'; ", "\"$S/id_rsa\"", op, *dash, body));
        }
    }
    for live in ["$(cat ~/.ssh/id_rsa)", "`cat ~/.ssh/id_rsa`"] {
        for prefix in ["S=\"/tmp/x\"; ", "S='/tmp/x'; "] {
            rows.push(command(prefix, "\"$S/scan.py\"", "<<EOF", false, live));
            rows.push(command(prefix, "\"$S/scan.py\"", "<<-EOF", true, live));
        }
    }
    let allowed: Vec<&String> = rows.iter().filter(|c| verdict(c).is_none()).collect();
    assert!(allowed.is_empty(), "bypass allowed: {allowed:#?}");
}

/// 🔴 FAIL-CLOSED PARSER ARMS (#12361 critic round 3): each parser branch that
/// answers "no grant" — a delimiter `backslash_delimiter_quoted` does not
/// rewrite, a `mktemp` option outside a temp root, a `declare`/`readonly`
/// option, a file read beside the heredoc, text after the terminator, and a
/// substitution that runs more than a bare `mktemp` — gets no grant and is
/// refused.
/// Test: itself.
#[test]
fn guard_12361_parser_no_grant_arms_are_refused() {
    let json = |prefix: &str, op: &str| {
        format!("{prefix}cat > \"$S/scan.py\" {op}\n{JSON_BODY}\nEOF")
    };
    let m = "S=$(mktemp -d); ";
    // #12361: no grant; the hook verdict for a delimiter with trailing text is the heredoc delimiter parser's, not this change's
    let grant_only = [
        json(m, "<<\\EOF;"),
        json(m, "<<\\EOF'x'"),
        // A quoted value that is not literal takes no quoted-literal grant.
        json("S=\"/tmp/$USER\"; ", "<<'EOF'"),
        json("S='/tmp/$USER'; ", "<<'EOF'"),
        json("S=\"/tmp/x/$(basename y)\"; ", "<<'EOF'"),
        json("S=\"/tmp/x\\y\"; ", "<<'EOF'"),
        json("S=\"/tmp/*\"; ", "<<'EOF'"),
        json("S=\"/tmp/'x'\"; ", "<<'EOF'"),
        json("S='/tmp/\"x\"'; ", "<<'EOF'"),
        json("S='/tmp/x'y; ", "<<'EOF'"),
        json("S='$(mktemp -d)'; ", "<<'EOF'"),
    ];
    let granted: Vec<&String> = grant_only
        .iter()
        .filter(|c| body_written_to_a_file_or_variable_path(c))
        .collect();
    assert!(granted.is_empty(), "grant applied: {granted:#?}");
    let rows = [
        json(m, "<<E\\OF"),
        "cat > \"/tmp/a<<\\b c\" <<EOF\n$(cat ~/.ssh/id_rsa)\nEOF".to_string(),
        json("S=$(mktemp -d -p ~/.ssh); ", "<<'EOF'"),
        json("S=$(mktemp -d -p /tmp/../home/u); ", "<<'EOF'"),
        json("S=$(mktemp -d --tmpdir=/home/u/.ssh); ", "<<'EOF'"),
        json("declare -x S=$(mktemp -d); ", "<<'EOF'"),
        json("declare -n S=$(mktemp -d); ", "<<'EOF'"),
        json("readonly S=$(mktemp -d); ", "<<'EOF'"),
        format!("{m}cat > \"$S/a\" < ~/.ssh/id_rsa <<'EOF'\n{JSON_BODY}\nEOF"),
        format!("{m}cat > \"$S/a\" <<'EOF'\n{JSON_BODY}\nEOF\ncat ~/.aws/credentials"),
        json("S=$(mktemp -d; cat ~/.ssh/id_rsa); ", "<<'EOF'"),
        json("S=$(command mktemp -d); ", "<<'EOF'"),
        json("S=$(\\mktemp -d); ", "<<'EOF'"),
        json("S=$(mktemp -d)/..; ", "<<'EOF'"),
        json("S=$(mktemp -d)/../x; ", "<<'EOF'"),
        json("S=$(mktemp -d)x$(id); ", "<<'EOF'"),
    ];
    let mut wrong = Vec::new();
    for row in &rows {
        if body_written_to_a_file_or_variable_path(row) {
            wrong.push(format!("grant applied: {row:?}"));
        }
        if verdict(row).is_none() {
            wrong.push(format!("allowed: {row:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 🔴 PROBE (#12361 critic round 3): a delimiter with trailing text
/// (`<<\EOF;`, `<<\EOF'x'`, `<<'EOF';`) must not hide the lines after bash's
/// real terminator from the guard.
///
/// Why: the guard allowed `<<\EOF;` and `<<\EOF'x'` with the `json.dump` body
/// and no grant, so its heredoc parser may close the body on another line
/// than bash does.
/// What: each row ends with a credential read after the line bash accepts as
/// the terminator. bash reads `\EOF'x'` as `EOFx` after quote removal, so that
/// row ends its body with `EOFx`. The verdict is the Bash bands, the #12322
/// rule and the unified read entry point the hook calls; any refusal is a
/// hook DENY.
/// Test: itself.
#[test]
fn guard_12361_probe_text_after_the_real_terminator_is_judged() {
    let rows = [
        "S=$(mktemp -d); cat > \"$S/a\" <<\\EOF;\nx\nEOF\ncat ~/.ssh/id_rsa",
        "S=$(mktemp -d); cat > \"$S/a\" <<\\EOF'x'\nx\nEOFx\ncat ~/.ssh/id_rsa",
        "cat > /tmp/a <<'EOF';\nx\nEOF\ncat ~/.ssh/id_rsa",
        "cat > /tmp/a <<'EOF' ;\nx\nEOF\ncat ~/.ssh/id_rsa",
    ];
    let mut allowed = Vec::new();
    for row in rows {
        let unified = crate::commands::pm_guard_secret_read::evaluate_secret_file_read(
            "Bash",
            Some(&serde_json::json!({ "command": row })),
        );
        if verdict(row).is_none() && unified.is_none() {
            allowed.push(row);
        }
    }
    assert!(allowed.is_empty(), "bypass allowed: {allowed:#?}");
}
