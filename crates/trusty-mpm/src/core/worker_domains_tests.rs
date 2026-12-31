//! Tests for the worker's allowed-host list (#14843).

use super::{DEFAULT_LIST, parse_domains, worker_allowed_domains_at};

/// The six hosts the list was seeded with.
const SEED: [&str; 6] = [
    "github.com",
    "api.github.com",
    "crates.io",
    "static.crates.io",
    "index.crates.io",
    "registry.npmjs.org",
];

/// #14843: the embedded list loads as the seed, and a comment, a trailing
/// comment or a blank line is ignored; the wildcard and port forms load.
#[test]
fn the_list_loads_and_skips_comments_and_blank_lines_14843() {
    assert_eq!(
        parse_domains(DEFAULT_LIST).expect("the default parses"),
        SEED
    );
    let text = "# a comment\n\n  github.com  # trailing\n*.example.com\ndb.example.com:5432\n";
    assert_eq!(
        parse_domains(text).expect("parses"),
        ["github.com", "*.example.com", "db.example.com:5432"]
    );
}

/// #14843: a line that is not one host, or a list with no host, is refused.
#[test]
fn a_bad_line_is_refused_14843() {
    for bad in [
        "*",
        "github.com extra",
        "Git.com",
        "a..b",
        "h:0",
        "h:70000",
        "x.*.com",
        "\n# only\n",
    ] {
        assert!(parse_domains(bad).is_err(), "{bad:?}");
    }
}

/// #14843: a missing, bad or empty override falls back to the embedded
/// default, never to an empty list.
#[test]
fn a_bad_or_missing_override_falls_back_to_the_default_14843() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join(super::OVERRIDE_FILE);
    assert_eq!(worker_allowed_domains_at(None), SEED);
    assert_eq!(worker_allowed_domains_at(Some(&file)), SEED, "missing");
    for body in ["not a host!\n", "# nothing\n\n", ""] {
        std::fs::write(&file, body).expect("write");
        assert_eq!(worker_allowed_domains_at(Some(&file)), SEED, "{body:?}");
    }
    assert_eq!(
        worker_allowed_domains_at(Some(dir.path())),
        SEED,
        "a directory"
    );
}

/// #14843: a good override replaces the default.
#[test]
fn a_good_override_replaces_the_default_14843() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join(super::OVERRIDE_FILE);
    std::fs::write(&file, "# override\nexample.com\n").expect("write");
    assert_eq!(worker_allowed_domains_at(Some(&file)), ["example.com"]);
}

/// #14843: the worker payload carries the loaded list, and the agent role
/// keeps its own constant list.
#[test]
fn the_worker_payload_carries_the_list_14843() {
    use crate::core::session_launch::{
        ALLOWED_DOMAINS, SandboxInputs, SandboxRole, project_policy,
    };
    let inputs = SandboxInputs::new("/ws", "/home/u");
    let domains = vec!["example.com".to_owned(), "*.example.org".to_owned()];
    let payload = crate::core::worker_sandbox::worker_policy(&inputs, &[], &domains);
    assert_eq!(
        payload.pointer("/sandbox/network/allowedDomains"),
        Some(&serde_json::json!(domains))
    );
    let agent = project_policy(SandboxRole::Agent, &inputs);
    assert_eq!(
        agent.pointer("/sandbox/network/allowedDomains"),
        Some(&serde_json::json!(ALLOWED_DOMAINS))
    );
}
