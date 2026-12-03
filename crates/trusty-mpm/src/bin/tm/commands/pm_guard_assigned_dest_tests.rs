//! A write destination spelled through a variable the same command assigns
//! is judged at the path the variable resolves to.

use super::tests::{Fixture, fixture, payload, pm_env};
use super::*;
use crate::commands::pm_guard_secret_read::evaluate_secret_file_read_in;
use serde_json::json;

fn pm_bash(fx: &Fixture, command: &str) -> Option<String> {
    evaluate(
        &payload(fx, "Bash", json!({ "command": command })),
        &pm_env(fx),
        MpmConfig::default,
    )
}

fn secret_bash(command: &str) -> Option<String> {
    evaluate_secret_file_read_in("Bash", Some(&json!({ "command": command })), None)
}

/// A variable destination that resolves to a protected path is refused, in
/// each spelling: `"$S"`, `${S}`, `"$S"/x`, a copy, a here-document, a
/// reassignment and `export`.
#[test]
fn a_variable_destination_resolving_to_an_anchor_is_refused_t8m() {
    let fx = fixture();
    let home = fx.home.display().to_string();
    let launch = format!("{home}/.trusty-mpm/architect-launch"); // path-literal: allow (guard input)
    let config = format!("{home}/.trusty-mpm/config.toml"); // path-literal: allow (guard input)
    for command in [
        "S=$HOME/.trusty-mpm/config.toml; echo x > \"$S\"".to_owned(), // path-literal: allow (guard input)
        "S=$HOME/.trusty-mpm/config.toml; cp /tmp/a \"$S\"".to_owned(), // path-literal: allow (guard input)
        format!("S={launch}; cat > \"$S/rec.json\" <<'EOF'\n{{}}\nEOF"),
        "S=/tmp/ok; S=$HOME/.trusty-mpm/config.toml; echo x > \"$S\"".to_owned(), // path-literal: allow (guard input)
        "S=$HOME/.trusty-mpm/config.toml && echo x > ${S}".to_owned(), // path-literal: allow (guard input)
        format!("S={launch}; echo x > \"$S\"/x"),
        format!("export S={config}; echo x > \"$S\""),
        format!("S={config}\necho x > \"$S\""),
        "S=~/.trusty-mpm/config.toml; echo x >> \"$S\"".to_owned(), // path-literal: allow (guard input)
    ] {
        let reason = pm_bash(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("trust anchor"), "{command}: {reason}");
    }
}

/// A variable destination plus a literal suffix that spells a secret-bearing
/// name is refused, as the `Write` tool to that name is.
#[test]
fn a_variable_destination_resolving_to_a_secret_name_is_refused_t8m() {
    for command in [
        "S=/tmp/x/.en; cat > \"${S}v\" <<'EOF'\nhello\nEOF",
        "S=/tmp/x/.en; cat > \"${S}\"v <<'EOF'\nhello\nEOF",
        "S=/tmp/x/.en; cat > \"$S\"v <<'EOF'\nhello\nEOF",
        "S=/tmp/x/.en; cat > \"${S}v\".local <<'EOF'\nhello\nEOF",
        "S=/tmp/x/id_r; cat > \"${S}sa\" <<'EOF'\nhello\nEOF",
        "S=/tmp/x/.en; echo hello > \"${S}v\"",
        "S=/tmp/x/.en; cp /tmp/a \"${S}v\"",
    ] {
        let reason = secret_bash(command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("#7266"), "{command}: {reason}");
    }
}

/// An ordinary variable destination under a temp directory with an ordinary
/// name is allowed by both rules, as before.
#[test]
fn an_ordinary_variable_destination_stays_allowed_t8m() {
    let fx = fixture();
    for command in [
        "S=/tmp/x; cat > \"$S/out.txt\" <<'EOF'\nhello\nEOF",
        "T=/tmp/scan && cp a.txt \"$T/b.txt\"",
        "D=/tmp/w; mkdir -p \"$D\" && echo hi > \"${D}/log.txt\"",
    ] {
        assert_eq!(pm_bash(&fx, command), None, "anchor rule denied: {command}");
        assert_eq!(secret_bash(command), None, "secret rule denied: {command}");
    }
}
