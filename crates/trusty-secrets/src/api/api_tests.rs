//! Unit tests for the `api` feature: name validation, the reference grammar,
//! wire decoding, and value redaction.
//!
//! Test: itself.

use super::methods::{CopyRequest, DeleteRequest, ListRequest, SetRequest};
use super::*;

/// Stand-in value, asserted absent from every rendered surface.
const FAKE_VALUE: &str = "sk-fake-9f3e2d1c0b";

/// Why: the key is a keychain account and an index row; every invalid shape
/// must be refused as `InvalidKey`, never accepted or reported as a different
/// failure.
/// Test: itself.
#[test]
fn api_key_validation_table() {
    for ok in ["API_KEY", "_private", "a", "openai.key-2", "9LIVES"] {
        assert_eq!(SecretKey::new(ok).expect(ok).as_str(), ok, "case is kept");
    }
    let long = "K".repeat(MAX_KEY_LEN + 1);
    for bad in [
        "",
        "has space",
        "has/slash",
        "-leading-dash",
        ".leading-dot",
        "tab\tinside",
        "nul\0inside",
        "back\\slash",
        "émoji",
        long.as_str(),
    ] {
        let err = SecretKey::new(bad).expect_err("must be refused");
        assert!(
            matches!(err, SecretsError::InvalidKey { .. }),
            "{bad:?} gave {err:?}"
        );
    }
}

/// Why: a vault is a keychain service and an index file stem; the grammar is
/// closed so an override cannot escape it.
/// Test: itself.
#[test]
fn api_vault_validation_table() {
    assert_eq!(
        VaultName::new("trusty/BobMatNyc/Trusty-Tools")
            .unwrap()
            .as_str(),
        "trusty/bobmatnyc/trusty-tools"
    );
    assert_eq!(
        VaultName::new("trusty/acme").unwrap().as_str(),
        "trusty/acme"
    );
    for bad in [
        "",
        "trusty",
        "trusty/",
        "trusty//repo",
        "trusty/a/b/c",
        "other/a",
        "/trusty/a",
        "trusty/../etc",
        "trusty/./x",
        "trusty/a\nb",
        "trusty/a\\b",
        "trusty/a b",
        "trusty/a/",
    ] {
        let err = VaultName::new(bad).expect_err("must be refused");
        assert!(
            matches!(err, SecretsError::InvalidName { what: "vault", .. }),
            "{bad:?} gave {err:?}"
        );
    }
}

/// Why: GitHub owners and repositories are case-insensitive; two spellings
/// of one remote must not split into two vaults.
/// Test: itself.
#[test]
fn api_owner_and_repo_fold_to_lowercase() {
    let owner = OwnerName::new("BobMatNyc").unwrap();
    let repo = RepoName::new("Trusty-Tools").unwrap();
    assert_eq!(
        VaultName::project(&owner, &repo).as_str(),
        "trusty/bobmatnyc/trusty-tools"
    );
    assert_eq!(VaultName::owner(&owner).as_str(), "trusty/bobmatnyc");
    assert!(matches!(
        OwnerName::new("a/b"),
        Err(SecretsError::InvalidName { what: "owner", .. })
    ));
    assert!(matches!(
        RepoName::new(".."),
        Err(SecretsError::InvalidName {
            what: "repository",
            ..
        })
    ));
}

/// Why: DOC-74 §15.3 fixes three forms; everything else is refused with the
/// variant that names the broken part.
/// Test: itself.
#[test]
fn api_reference_grammar_table() {
    let r = SecretRef::parse("secret://API_KEY").unwrap();
    assert_eq!(r.key().as_str(), "API_KEY");
    assert_eq!(r.pinned_vault(), None);

    let r = SecretRef::parse("secret://BobMatNyc/API_KEY").unwrap();
    assert_eq!(r.pinned_vault().unwrap().as_str(), "trusty/bobmatnyc");

    let r = SecretRef::parse("secret://bobmatnyc/trusty-tools/API_KEY").unwrap();
    assert_eq!(
        r.pinned_vault().unwrap().as_str(),
        "trusty/bobmatnyc/trusty-tools"
    );

    for bad in [
        "API_KEY",
        "secret:/API_KEY",
        "SECRET://API_KEY",
        " secret://API_KEY",
        "secret://",
        "secret://a//KEY",
        "secret://API_KEY/",
        "secret://a/b/c/KEY",
        "secret://a/KEY\n",
    ] {
        let err = SecretRef::parse(bad).expect_err(bad);
        assert!(
            matches!(err, SecretsError::InvalidReference { .. }),
            "{bad:?} gave {err:?}"
        );
    }
    assert!(matches!(
        SecretRef::parse("secret://has space"),
        Err(SecretsError::InvalidKey { .. })
    ));
    assert!(matches!(
        SecretRef::parse("secret://../KEY"),
        Err(SecretsError::InvalidName { what: "owner", .. })
    ));
}

/// Why: a reference written back out (e.g. into a `.env`) must parse to the
/// same reference.
/// Test: itself.
#[test]
fn api_reference_display_round_trips() {
    for raw in [
        "secret://API_KEY",
        "secret://acme/API_KEY",
        "secret://acme/web/API_KEY",
    ] {
        let parsed: SecretRef = raw.parse().unwrap();
        assert_eq!(parsed.to_string(), raw);
    }
}

/// Why: an operator who pastes a value where a name belongs must not see the
/// value echoed back in an error.
/// Test: itself.
#[test]
fn api_errors_never_echo_rejected_input() {
    let pasted = format!("{FAKE_VALUE} ");
    let errors = [
        SecretKey::new(&pasted).unwrap_err(),
        VaultName::new(&format!("trusty/{pasted}")).unwrap_err(),
        OwnerName::new(&pasted).unwrap_err(),
        SecretRef::parse(&format!("secret://{pasted}")).unwrap_err(),
        BackendId::new(&pasted).unwrap_err(),
    ];
    for err in errors {
        let shown = format!("{err} / {err:?}");
        assert!(!shown.contains(FAKE_VALUE), "error echoed input: {shown}");
    }
}

/// Why: the wire is a trust boundary; a bad name or an unexpected field must
/// fail at decode rather than reach a handler.
/// Test: itself.
#[test]
fn api_requests_fail_closed_on_bad_names_and_unknown_fields() {
    let ok: ListRequest = serde_json::from_str(r#"{"vault":"trusty/acme/web"}"#).unwrap();
    assert_eq!(ok.vault.as_str(), "trusty/acme/web");

    assert!(serde_json::from_str::<ListRequest>(r#"{"vault":"trusty/../x"}"#).is_err());
    assert!(serde_json::from_str::<ListRequest>(r#"{"vault":"trusty/acme","extra":1}"#).is_err());
    assert!(
        serde_json::from_str::<DeleteRequest>(r#"{"vault":"trusty/acme","key":"a b"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<CopyRequest>(r#"{"from_backend":"keychain","to_backend":"BAD ID"}"#)
            .is_err()
    );
    let copy: CopyRequest =
        serde_json::from_str(r#"{"from_backend":"keychain","to_backend":"onepassword"}"#).unwrap();
    assert!(copy.keys.is_empty(), "keys default to every indexed key");
}

/// Why: QA regression class from PR #2427 — `{:?}` of a value-carrying type
/// must never render the value.
/// Test: itself.
#[test]
fn api_debug_of_value_carrying_types_hides_the_value() {
    let value = SecretValue::new(FAKE_VALUE);
    let shown = format!("{value:?}");
    assert!(!shown.contains(FAKE_VALUE), "{shown}");
    assert!(shown.contains(&FAKE_VALUE.chars().count().to_string()));

    let request: SetRequest = serde_json::from_str(&format!(
        r#"{{"vault":"trusty/acme","key":"API_KEY","value":"{FAKE_VALUE}"}}"#
    ))
    .unwrap();
    assert_eq!(request.value.expose(), FAKE_VALUE, "the wire carries it");
    let shown = format!("{request:?} {request:#?}");
    assert!(!shown.contains(FAKE_VALUE), "{shown}");
}

/// Why: a grant token must never reach `Debug` output, and output that is
/// empty or drops the field must not pass as redacted.
/// What: each type is checked on its own, in `{:?}` and `{:#?}`.
/// Test: itself.
#[test]
fn api_debug_of_token_carrying_types_hides_the_token() {
    use super::methods::{ExecGrantResponse, ResolveRequest, RevokeRequest};
    let granted: ExecGrantResponse = serde_json::from_str(&format!(
        r#"{{"token":"{FAKE_TOKEN}","expires_at":7,"ttl_secs":60}}"#
    ))
    .unwrap();
    let resolve = ResolveRequest::new(FAKE_TOKEN, SecretKey::new("API_KEY").unwrap());
    let revoke = RevokeRequest::new(FAKE_TOKEN);
    for token in [&granted.token, &resolve.token, &revoke.token] {
        assert_eq!(token, FAKE_TOKEN, "the type carries it");
    }
    for (name, compact, pretty) in [
        (
            "ExecGrantResponse",
            format!("{granted:?}"),
            format!("{granted:#?}"),
        ),
        (
            "ResolveRequest",
            format!("{resolve:?}"),
            format!("{resolve:#?}"),
        ),
        (
            "RevokeRequest",
            format!("{revoke:?}"),
            format!("{revoke:#?}"),
        ),
    ] {
        for (form, shown) in [("compact", compact), ("pretty", pretty)] {
            assert!(
                !shown.contains(FAKE_TOKEN),
                "{name} {form} debug output shows the token: {shown:?}"
            );
            assert!(
                shown.starts_with(name) && shown.contains(r#"token: "<redacted>""#),
                "{name} {form} debug output lacks the redacted token field: {shown:?}"
            );
        }
    }
}

/// Why: #9073 — callers build requests through constructors, so a
/// constructor's defaults must equal what the wire decodes when the optional
/// fields are omitted, and its output must decode on a server that denies
/// unknown fields.
/// Test: itself.
#[test]
fn api_request_constructors_match_the_wire_shape() {
    fn round_trip<T: serde::Serialize + serde::de::DeserializeOwned>(request: &T) -> T {
        serde_json::from_value(serde_json::to_value(request).unwrap()).unwrap()
    }
    let vault = VaultName::new("trusty/acme/web").unwrap();
    let key = SecretKey::new("API_KEY").unwrap();
    let (keychain, other) = (
        BackendId::keychain(),
        BackendId::new("onepassword").unwrap(),
    );

    let list = ListRequest::new(vault.clone());
    assert_eq!(round_trip(&list), list);
    let delete = DeleteRequest::new(vault.clone(), key.clone());
    assert_eq!(round_trip(&delete), delete);
    let set = round_trip(&SetRequest::new(
        vault,
        key.clone(),
        SecretValue::new(FAKE_VALUE),
    ));
    assert_eq!((set.key, set.value.expose()), (key.clone(), FAKE_VALUE));

    let every: CopyRequest =
        serde_json::from_str(r#"{"from_backend":"keychain","to_backend":"onepassword"}"#).unwrap();
    let copy = CopyRequest::new(keychain, other);
    assert_eq!(
        copy, every,
        "an omitted `keys` and `new` both mean every key"
    );
    assert_eq!(round_trip(&copy), copy);
    let narrowed = copy.with_keys([key.clone()]);
    assert_eq!(narrowed.keys, vec![key]);
    assert_eq!(round_trip(&narrowed), narrowed);
}

/// A stand-in grant token, asserted absent from every `Debug` rendering.
const FAKE_TOKEN: &str = "tok-fake-4b8e1f0a9c7d";

/// Why: #9070 AC 6 — a token or a value never reaches `Debug` output.
/// Test: itself.
#[test]
fn api_exec_grant_types_redact_tokens_and_values() {
    use super::methods::{ExecGrantResponse, ResolveRequest, ResolveResponse, RevokeRequest};
    let key = SecretKey::new("API_KEY").unwrap();
    let granted: ExecGrantResponse = serde_json::from_str(&format!(
        r#"{{"token":"{FAKE_TOKEN}","expires_at":7,"ttl_secs":60}}"#
    ))
    .unwrap();
    let resolve = ResolveRequest::new(FAKE_TOKEN, key);
    let revoke = RevokeRequest::new(FAKE_TOKEN);
    let answer: ResolveResponse =
        serde_json::from_str(&format!(r#"{{"key":"API_KEY","value":"{FAKE_VALUE}"}}"#)).unwrap();
    assert_eq!(answer.value.expose(), FAKE_VALUE, "the wire carries it");
    let shown = format!("{granted:?} {granted:#?} {resolve:?} {revoke:#?} {answer:?} {answer:#?}");
    assert!(!shown.contains(FAKE_TOKEN), "{shown}");
    assert!(!shown.contains(FAKE_VALUE), "{shown}");
    assert!(shown.contains("API_KEY"), "{shown}");
}

/// Why: #9070 — the clients build these requests through constructors, so
/// `new` must equal what the wire decodes and decode on a server that denies
/// unknown fields; an omitted `one_shot` means reusable.
/// Test: itself.
#[test]
fn api_exec_grant_requests_match_the_wire_shape() {
    use super::methods::{ExecGrantRequest, ResolveRequest, RevokeRequest};
    let key = SecretKey::new("API_KEY").unwrap();
    let wire: ExecGrantRequest =
        serde_json::from_str(r#"{"child_pid":4242,"keys":["API_KEY"],"ttl_secs":60}"#).unwrap();
    let built = ExecGrantRequest::new(4242, [key.clone()], 60);
    assert_eq!(built, wire);
    let back: ExecGrantRequest =
        serde_json::from_value(serde_json::to_value(built.one_shot()).unwrap()).unwrap();
    assert!(back.one_shot);
    let resolve = ResolveRequest::new(FAKE_TOKEN, key);
    let back: ResolveRequest =
        serde_json::from_value(serde_json::to_value(&resolve).unwrap()).unwrap();
    assert_eq!(back, resolve);
    let revoke = RevokeRequest::new(FAKE_TOKEN);
    let back: RevokeRequest =
        serde_json::from_value(serde_json::to_value(&revoke).unwrap()).unwrap();
    assert_eq!(back, revoke);
    for extra in [
        r#"{"token":"t","key":"K","project":"/repo"}"#,
        r#"{"token":"t","pid":1}"#,
    ] {
        assert!(
            serde_json::from_str::<ResolveRequest>(extra).is_err(),
            "{extra}"
        );
        assert!(
            serde_json::from_str::<RevokeRequest>(extra).is_err(),
            "{extra}"
        );
    }
}

/// Why: #14196 — a request that names no site is byte for byte what it was,
/// so an older server still takes it; one that names a site carries it as
/// `destination`, and a spelling that is not an exact origin does not decode.
/// Test: itself.
#[test]
fn api_destination_is_written_only_when_named() {
    use super::methods::{ExecGrantRequest, ResolveRequest};
    let key = SecretKey::new("API_KEY").unwrap();
    let site = SiteOrigin::new("https://a.example.com").unwrap();
    let grant = ExecGrantRequest::new(4242, [key.clone()], 60);
    let resolve = ResolveRequest::new("t", key);
    assert_eq!(
        serde_json::to_string(&grant).unwrap(),
        r#"{"child_pid":4242,"keys":["API_KEY"],"ttl_secs":60,"one_shot":false}"#
    );
    assert_eq!(
        serde_json::to_string(&resolve).unwrap(),
        r#"{"token":"t","key":"API_KEY"}"#
    );
    let named = resolve.for_destination(site.clone());
    let wire = r#"{"token":"t","key":"API_KEY","destination":"https://a.example.com"}"#;
    assert_eq!(serde_json::to_string(&named).unwrap(), wire);
    assert_eq!(serde_json::from_str::<ResolveRequest>(wire).unwrap(), named);
    let grant = serde_json::to_value(grant.for_destination(site)).unwrap();
    assert_eq!(grant["destination"], "https://a.example.com");
    let bad = wire.replace("https://a.example.com", "https://a.example.com/");
    assert!(serde_json::from_str::<ResolveRequest>(&bad).is_err());
}

/// Why: #14196 — equal text is the whole comparison, so every spelling a
/// browser would rewrite, and every wildcard, is refused.
/// Test: itself.
#[test]
fn api_site_origin_table() {
    for good in [
        "https://a.example.com",
        "https://a.example.com:8443",
        "https://127.0.0.1",
        "http://localhost:3000",
        "http://127.0.0.1",
    ] {
        assert_eq!(SiteOrigin::new(good).unwrap().as_str(), good);
    }
    let long = format!("https://{}", "a".repeat(263));
    for bad in [
        "",
        "*",
        "https://",
        "https://*",
        "https://*.example.com",
        "a.example.com",
        "http://a.example.com",
        "ws://a.example.com",
        "HTTPS://a.example.com",
        "https://A.example.com",
        "https://a.example.com.",
        "https://a..example.com",
        "https://-a.example.com",
        "https://a.example.com/",
        "https://a.example.com/path",
        "https://user@a.example.com",
        "https://a.example.com:443",
        "http://localhost:80",
        "https://a.example.com:",
        "https://a.example.com:0",
        "https://a.example.com:08443",
        "https://a.example.com:65536",
        "https://a.example.com:1:2",
        "https://[::1]",
        "https://b\u{fc}cher.example",
        " https://a.example.com",
        "https://a.example.com\n",
        long.as_str(),
    ] {
        let error = SiteOrigin::new(bad).unwrap_err().to_string();
        assert!(bad.len() < 4 || !error.contains(bad), "{error}");
    }
}

/// Why: #9070 slice 3 — the flag request decodes the documented shape, its
/// constructor builds the same value, and a `pid` param is refused, so a
/// caller can never name the process the server judges.
/// Test: itself.
#[test]
fn api_set_agents_may_use_request_matches_the_wire_shape() {
    use super::methods::SetAgentsMayUseRequest;
    let wire: SetAgentsMayUseRequest =
        serde_json::from_str(r#"{"vault":"trusty/acme/web","key":"API_KEY","allowed":true}"#)
            .unwrap();
    let built = SetAgentsMayUseRequest::new(
        VaultName::new("trusty/acme/web").unwrap(),
        SecretKey::new("API_KEY").unwrap(),
        true,
    );
    assert_eq!(built, wire);
    for bad in [
        r#"{"vault":"trusty/acme/web","key":"API_KEY","allowed":true,"pid":1}"#,
        r#"{"vault":"trusty/acme/web","key":"API_KEY"}"#,
        r#"{"vault":"trusty/acme/web","key":"bad key","allowed":true}"#,
    ] {
        assert!(
            serde_json::from_str::<SetAgentsMayUseRequest>(bad).is_err(),
            "{bad}"
        );
    }
}

/// Why: #9066 — the console builds the bridge assertion with `api` only; the
/// wire shape is pinned, the constructors are consistent, an unknown field
/// (a pid) is refused, and every bridged name runs its direct method.
/// Test: itself.
#[test]
fn api_bridge_assertion_wire_shape_and_consistency() {
    use super::bridge::{direct_method, method as bridged};
    use super::methods::method;
    let wire = serde_json::to_value(BridgeAssertion::mapped(true)).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({"agent_parent": true, "source": "mapped"})
    );
    for built in [
        BridgeAssertion::mapped(false),
        BridgeAssertion::mapped(true),
        BridgeAssertion::unmappable(),
        BridgeAssertion::unreadable(),
    ] {
        assert!(built.is_consistent(), "{built:?}");
    }
    // #9067 Architect Q5: an unmappable client is an agent (fail closed).
    assert_eq!(
        serde_json::to_value(BridgeAssertion::unmappable()).unwrap(),
        serde_json::json!({"agent_parent": true, "source": "unmappable"})
    );
    let unmappable_clear: BridgeAssertion =
        serde_json::from_str(r#"{"agent_parent":false,"source":"unmappable"}"#).unwrap();
    assert!(!unmappable_clear.is_consistent());
    let unreadable_clear: BridgeAssertion =
        serde_json::from_str(r#"{"agent_parent":false,"source":"unreadable"}"#).unwrap();
    assert!(!unreadable_clear.is_consistent());
    for bad in [
        r#"{"agent_parent":false,"source":"mapped","pid":1}"#,
        r#"{"agent_parent":false,"source":"trusted"}"#,
        r#"{"agent_parent":false}"#,
    ] {
        assert!(
            serde_json::from_str::<BridgeAssertion>(bad).is_err(),
            "{bad}"
        );
    }
    assert_eq!(BRIDGE_FIELD, "bridge");
    for (name, direct) in [
        (bridged::LIST, method::LIST),
        (bridged::SET, method::SET),
        (bridged::DELETE, method::DELETE),
        (bridged::COPY, method::COPY),
        (bridged::SET_AGENTS_MAY_USE, method::SET_AGENTS_MAY_USE),
    ] {
        assert_eq!(direct_method(name), Some(direct));
    }
    // #9067: the scope picker is bridged too; a literal pins the wire name.
    assert_eq!(direct_method("secrets.bridge.scopes"), Some(method::SCOPES));
    assert_eq!(direct_method(method::SET), None);
    assert_eq!(direct_method("secrets.bridge.resolve"), None);
}

/// Why: #9066 — `mask_secret` is reachable from `api`, the only feature the
/// console bridge links, and masks a specimen there as `store` does
/// (#10394: first 4, last 5, length).
/// Test: itself.
#[test]
fn api_mask_secret_masks_a_specimen_value() {
    const SPECIMEN: &str = "SPECIMEN-9066-value-Qx7Lm2";
    let masked = mask_secret(SPECIMEN);
    assert!(!masked.contains(SPECIMEN), "{masked}");
    assert_eq!(masked, "SPEC…x7Lm2 [26 chars]");
}

/// Why: #10998 — the source locator is checked at the wire: both of its
/// forms round-trip, a bad Keychain label or an unknown field is refused,
/// and `from_source` names exactly the one destination key.
/// Test: itself.
#[test]
fn api_copy_source_round_trips_and_refuses_bad_labels() {
    use super::methods::{CopySource, KeychainLabel};
    let item: CopySource = serde_json::from_str(
        r#"{"keychain_item":{"service":"gh:github.com","account":"Octo Cat"}}"#,
    )
    .unwrap();
    let label = |text: &str| KeychainLabel::new(text).unwrap();
    assert_eq!(
        item,
        CopySource::keychain_item(label("gh:github.com"), label("Octo Cat"))
    );
    let vault: CopySource =
        serde_json::from_str(r#"{"vault":{"vault":"trusty/acme","key":"GH_PAT"}}"#).unwrap();
    let pat = SecretKey::new("GH_PAT").unwrap();
    assert_eq!(
        vault,
        CopySource::vault(VaultName::new("trusty/acme").unwrap(), pat.clone())
    );
    for bad in [
        r#"{"keychain_item":{"service":"","account":"a"}}"#,
        r#"{"keychain_item":{"service":"s\u0007","account":"a"}}"#,
        r#"{"keychain_item":{"service":" s","account":"a"}}"#,
        r#"{"keychain_item":{"service":"s","account":"a","value":"x"}}"#,
        r#"{"vault":{"vault":"other/acme","key":"K"}}"#,
        r#"{"file":{"path":"/etc/passwd"}}"#,
    ] {
        assert!(serde_json::from_str::<CopySource>(bad).is_err(), "{bad}");
    }
    assert!(KeychainLabel::new(&"x".repeat(256)).is_err());

    let keychain = BackendId::keychain();
    let request = CopyRequest::new(keychain.clone(), keychain).from_source(vault, pat.clone());
    assert_eq!(request.keys, vec![pat]);
    let wire = serde_json::to_value(&request).unwrap();
    assert_eq!(wire["source"]["vault"]["key"], "GH_PAT");
    let back: CopyRequest = serde_json::from_value(wire).unwrap();
    assert_eq!(back, request);
}

/// Why: #10998 regression — a request without `source` serializes exactly
/// as before (no `source` field), so an older server still accepts it.
/// Test: itself.
#[test]
fn api_copy_request_without_source_keeps_the_old_wire_shape() {
    let request = CopyRequest::new(BackendId::keychain(), BackendId::file())
        .with_keys([SecretKey::new("API_KEY").unwrap()]);
    let wire = serde_json::to_value(&request).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({"from_backend": "keychain", "to_backend": "file", "keys": ["API_KEY"]})
    );
    assert!(request.source.is_none());
}

/// Why: #11786 AC8 — a Keychain time-out's text named no item and no cause.
/// What: the `keychain` time-out text names the item's service and a macOS
/// Keychain authorization prompt as the likely cause; another backend's
/// text names neither. Red before the fix: neither was named.
/// Test: itself.
#[test]
fn keychain_timeout_text_names_the_item_service_and_the_prompt() {
    let timeout = |backend: &str| SecretsError::Timeout {
        backend: backend.to_owned(),
        operation: "get",
        vault: "trusty-secrets.agents-deny-migrated".to_owned(),
        key: "trusty/acme/web".to_owned(),
        waited: std::time::Duration::from_secs(5),
    };
    let text = timeout("keychain").to_string();
    assert!(
        text.contains("Keychain item `trusty-secrets.agents-deny-migrated`"),
        "{text}"
    );
    assert!(
        text.contains("Keychain authorization prompt") && text.contains("Always Allow"),
        "{text}"
    );
    let text = timeout("onepassword").to_string();
    assert!(!text.contains("authorization prompt"), "{text}");
}
