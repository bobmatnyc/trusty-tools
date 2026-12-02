//! Unsupported member passthrough: `tctl <member> <verb> [args]`.
//!
//! Why: DOC-5 §2 planned a generic passthrough that forwards any member verb.
//! It was never built, yet `tctl <member> doctor` answered "not yet
//! implemented" and its form was advertised in `--help` (#12476). The form is
//! now hidden from `--help`; a caller who still types it is told the command
//! that does the job.
//!
//! What: [`run`] prints a refusal that names the member binary itself and the
//! controller's own checks (`tctl doctor --self-check`, `tctl stack doctor`),
//! and returns [`EXIT_NOT_IMPLEMENTED`]. Nothing is forwarded.
//!
//! Test: `refusal_names_the_member_binary_and_tctl_checks`,
//! `every_path_exits_non_zero`; `health_passthrough_stub_exits_non_zero`
//! (tests/passthrough_stub_exit.rs).

use serde::Serialize;

/// Exit code for the unsupported passthrough.
// #10585: a stub that exits 0 reads as a passing check to install validation.
pub const EXIT_NOT_IMPLEMENTED: i32 = 2;

/// The `--json` form of the refusal.
#[derive(Debug, Serialize)]
struct Refusal {
    command: String,
    status: &'static str,
    message: String,
    use_instead: Vec<String>,
}

/// The commands that do what `tctl <member> <verb> [args]` asked for.
///
/// Why: a refusal is only useful when it names the command to run (#12476).
/// What: `<member> <verb> [args]` run directly, then the controller's
/// self-check and stack doctor for `<member>`. With no member, placeholders.
/// Test: `refusal_names_the_member_binary_and_tctl_checks`.
fn use_instead(args: &[String]) -> Vec<String> {
    let member = args.first().map_or("<member>", String::as_str);
    let direct = if args.len() < 2 {
        format!("{member} <verb>")
    } else {
        args.join(" ")
    };
    vec![
        direct,
        format!("tctl doctor --self-check {member}"),
        format!("tctl stack doctor {member}"),
    ]
}

/// The one-line human refusal for `args`.
///
/// Why: shared by [`run`] and its tests so both read the same text.
/// What: names the refused form and every command from [`use_instead`].
/// Test: `refusal_names_the_member_binary_and_tctl_checks`.
pub fn refusal_message(args: &[String]) -> String {
    let typed = if args.is_empty() {
        "tctl <member> <verb>".to_owned()
    } else {
        format!("tctl {}", args.join(" "))
    };
    let alternatives = use_instead(args)
        .iter()
        .map(|c| format!("`{c}`"))
        .collect::<Vec<_>>()
        .join(", or ");
    format!(
        "`{typed}`: tctl does not forward member commands (not implemented). \
         Run {alternatives}."
    )
}

/// Handle `tctl <member> <verb> [args]`.
///
/// Why: clap's `external_subcommand` still routes an unknown first token here;
/// the caller must get a non-zero exit and the real command, never a silent
/// success (#10585, #12476).
///
/// What: prints [`refusal_message`] on stderr, or a JSON object on stdout with
/// `--json`, and returns [`EXIT_NOT_IMPLEMENTED`].
///
/// Test: `every_path_exits_non_zero`,
/// `health_passthrough_stub_exits_non_zero`.
pub fn run(args: &[String], json: bool) -> i32 {
    // #12476: name the real command instead of a Phase-0 "not yet implemented".
    let message = refusal_message(args);
    if json {
        let refusal = Refusal {
            command: args.join(" "),
            status: "unsupported",
            message,
            use_instead: use_instead(args),
        };
        match serde_json::to_string_pretty(&refusal) {
            Ok(s) => println!("{s}"),
            Err(e) => eprintln!("tctl: failed to render JSON: {e}"),
        }
    } else {
        eprintln!("{message}");
    }
    EXIT_NOT_IMPLEMENTED
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    /// Why: #12476 — the refusal must name the command that does the job.
    /// What: `tctl trusty-memory doctor` names `trusty-memory doctor` and both
    /// tctl checks for that member.
    /// Test: This is the test.
    #[test]
    fn refusal_names_the_member_binary_and_tctl_checks() {
        let msg = refusal_message(&argv(&["trusty-memory", "doctor"]));
        assert!(msg.contains("`trusty-memory doctor`"), "{msg}");
        assert!(
            msg.contains("`tctl doctor --self-check trusty-memory`"),
            "{msg}"
        );
        assert!(msg.contains("`tctl stack doctor trusty-memory`"), "{msg}");
        assert!(!msg.contains("Phase 0"), "{msg}");
    }

    /// Why: #10585 — no path through the refusal may exit 0.
    /// What: two-token, one-token and empty argv, human and JSON.
    /// Test: This is the test.
    #[test]
    fn every_path_exits_non_zero() {
        for args in [argv(&["trusty-search", "doctor"]), argv(&["x"]), argv(&[])] {
            assert_eq!(run(&args, false), EXIT_NOT_IMPLEMENTED);
            assert_eq!(run(&args, true), EXIT_NOT_IMPLEMENTED);
        }
        assert_ne!(EXIT_NOT_IMPLEMENTED, 0);
    }
}
