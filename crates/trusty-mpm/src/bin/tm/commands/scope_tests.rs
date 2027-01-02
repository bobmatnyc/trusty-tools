//! Tests for `tm scope` (#14699).

use clap::Parser;
use trusty_common::uds::server::RpcError;
use trusty_mpm::scope::wire::{GrantView, ListResult};

use super::{refusal_text, render_grants, worker_seatbelt};
use crate::cli::{Cli, Command, ScopeAction};

#[test]
fn cli_parses_every_scope_verb() {
    let parse = |args: &[&str]| {
        Cli::try_parse_from(["tm", "scope"].into_iter().chain(args.iter().copied()))
    };
    let cli = parse(&[
        "grant",
        "--to",
        "S",
        "--palace",
        "p",
        "--verbs",
        "read,write",
        "--ttl",
        "2h",
    ])
    .expect("grant");
    match cli.command {
        Some(Command::Scope {
            action:
                ScopeAction::Grant {
                    to,
                    palace,
                    verbs,
                    ttl,
                },
        }) => {
            assert_eq!(
                (to.as_str(), palace.as_str(), ttl.as_str()),
                ("S", "p", "2h")
            );
            assert_eq!(verbs, ["read", "write"]);
        }
        other => panic!("{other:?}"),
    }
    assert!(parse(&["revoke", "g-1"]).is_ok());
    assert!(parse(&["grants"]).is_ok());
    assert!(parse(&["grants", "--json"]).is_ok());
    // Every grant flag is required; `revoke` needs an id.
    assert!(parse(&["grant", "--to", "S", "--palace", "p", "--ttl", "2h"]).is_err());
    assert!(parse(&["grant", "--palace", "p", "--verbs", "read", "--ttl", "2h"]).is_err());
    assert!(parse(&["grant", "--to", "S", "--palace", "p", "--verbs", "read"]).is_err());
    assert!(parse(&["revoke"]).is_err());
    // #14843: the hidden seatbelt verb needs its payload.
    assert!(parse(&["worker-seatbelt", "--settings", "{}"]).is_ok());
    assert!(parse(&["worker-seatbelt"]).is_err());
    // No flag names the issuer.
    assert!(
        parse(&[
            "grant", "--from", "X", "--to", "S", "--palace", "p", "--verbs", "read", "--ttl", "1h"
        ])
        .is_err()
    );
}

#[test]
fn render_grants_prints_one_row_per_grant() {
    let list = ListResult {
        grants: vec![GrantView {
            grant_id: "g-1".into(),
            grantee_session_id: "S".into(),
            target_palace_id: "p".into(),
            verbs: vec!["read".into()],
            issued_at: "2027-01-15T08:00:00Z".into(),
            expires_at: "2027-01-15T10:00:00Z".into(),
        }],
    };
    assert_eq!(
        render_grants(&list),
        "g-1  to S  palace p  read  expires 2027-01-15T10:00:00Z\n"
    );
    assert_eq!(
        render_grants(&ListResult { grants: vec![] }),
        "no live grants issued by this session\n"
    );
}

#[test]
fn a_refusal_names_its_code() {
    let e = RpcError::new(-32003, "only a PM session may do this; caller is micro")
        .with_data(serde_json::json!({"error": "not_pm_session"}));
    assert_eq!(
        refusal_text(&e),
        "tm scope: only a PM session may do this; caller is micro (not_pm_session)"
    );
}

/// #14843: the verb renders the payload's deny, and refuses JSON that does
/// not parse or names no deny list.
#[test]
fn worker_seatbelt_prints_the_profile_of_the_payload_14843() {
    let settings =
        r#"{"sandbox":{"filesystem":{"denyRead":["/s/palaces"],"denyWrite":["/s/palaces"]}}}"#;
    let profile = worker_seatbelt(settings).expect("a profile");
    assert!(
        profile.contains(r#"(deny file-read* (subpath "/s/palaces"))"#),
        "{profile}"
    );
    assert!(
        profile.contains(r#"(deny file-write* (subpath "/s/palaces"))"#),
        "{profile}"
    );
    assert!(worker_seatbelt("not json").is_err());
    assert!(worker_seatbelt("{}").is_err());
}
