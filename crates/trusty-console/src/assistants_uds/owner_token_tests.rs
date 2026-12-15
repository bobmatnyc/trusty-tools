//! The owner decision arm by arm, and the owner config resolution (#13070).
//!
//! What: every refusal case starts from the one passing case and changes one
//! input, so a check that failed open would turn that case into the owner
//! and fail its assertion. #13140: every refusal case is `Chat`, never no
//! origin. #12975: the owner is `Chat` plus the owner flag, never `Cli`.

use std::net::SocketAddr;
use std::path::Path;

use axum::http::{HeaderMap, HeaderValue};

use super::owner_config::{AssistantsSection, OWNER_TOKEN_HEADER, OwnerConfig};
use super::owner_origin::{AskIdentity, OwnerToken, ask_origin, is_owner};
use super::owner_origin_tests::{TOKEN, TokenFile};
use super::{AskOrigin, MIN_PROTOCOL_VERSION, OWNER_PROTOCOL_VERSION};
use crate::tailnet_peer::{AdmittedBy, PeerIdentity};

const OWNER: &str = "owner@example.com";
/// #13140: what every non-owner arm forwards; #12975: with no owner flag.
const CHAT: AskIdentity = AskIdentity::CHAT;
/// #12975: what the one owner arm forwards: `chat` plus the owner flag.
const OWNER_CHAT: AskIdentity = AskIdentity::OWNER_FOR_TESTS;

fn tailnet(login: &str, tagged: bool) -> AdmittedBy {
    let peer: SocketAddr = "198.51.100.2:5555".parse().expect("addr");
    AdmittedBy::Tailnet {
        peer,
        identity: Some(PeerIdentity {
            login: login.to_owned(),
            tagged,
            node_name: None,
        }),
    }
}

fn headers(values: &[&str]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for v in values {
        map.append(OWNER_TOKEN_HEADER, HeaderValue::from_str(v).expect("value"));
    }
    map
}

/// One decision-table row: name, listener mark, owner config, headers, expected log fact.
type Case<'a> = (
    &'a str,
    Option<&'a AdmittedBy>,
    Option<&'a OwnerConfig>,
    HeaderMap,
    OwnerToken,
);

/// The passing case, then each arm that must not be owner, with its log fact.
#[test]
fn the_decision_table() {
    let file = TokenFile::new(0o600);
    let owner = file.owner();
    let good = headers(&[TOKEN]);
    let me = tailnet(OWNER, false);
    assert_eq!(
        ask_origin(Some(&me), Some(&owner), &good),
        (OWNER_CHAT, OwnerToken::Accepted)
    );

    let wrong_same_len = "f".repeat(TOKEN.len());
    let wrong_short = &TOKEN[..TOKEN.len() - 1];
    let wrong_long = format!("{TOKEN}0");
    let no_identity = AdmittedBy::Tailnet {
        peer: "198.51.100.2:5555".parse().expect("addr"),
        identity: None,
    };
    let other = tailnet("other@example.com", false);
    let tagged = tailnet(OWNER, true);
    let blank_login = OwnerConfig {
        login: "  ".to_owned(),
        token_file: file.path.clone(),
    };
    let cases: [Case<'_>; 11] = [
        (
            "no token",
            Some(&me),
            Some(&owner),
            HeaderMap::new(),
            OwnerToken::Absent,
        ),
        (
            "wrong token",
            Some(&me),
            Some(&owner),
            headers(&[&wrong_same_len]),
            OwnerToken::Rejected,
        ),
        (
            "short token",
            Some(&me),
            Some(&owner),
            headers(&[wrong_short]),
            OwnerToken::Rejected,
        ),
        (
            "long token",
            Some(&me),
            Some(&owner),
            headers(&[&wrong_long]),
            OwnerToken::Rejected,
        ),
        (
            "repeated header",
            Some(&me),
            Some(&owner),
            headers(&[TOKEN, TOKEN]),
            OwnerToken::Rejected,
        ),
        (
            "config absent",
            Some(&me),
            None,
            good.clone(),
            OwnerToken::NotChecked,
        ),
        (
            "blank login",
            Some(&me),
            Some(&blank_login),
            good.clone(),
            OwnerToken::NotChecked,
        ),
        (
            "loopback",
            Some(&AdmittedBy::Loopback),
            Some(&owner),
            good.clone(),
            OwnerToken::NotChecked,
        ),
        (
            "unmarked",
            None,
            Some(&owner),
            good.clone(),
            OwnerToken::NotChecked,
        ),
        (
            "tagged peer",
            Some(&tagged),
            Some(&owner),
            good.clone(),
            OwnerToken::NotChecked,
        ),
        (
            "wrong login",
            Some(&other),
            Some(&owner),
            good.clone(),
            OwnerToken::NotChecked,
        ),
    ];
    for (name, admitted, config, hdrs, fact) in cases {
        assert_eq!(ask_origin(admitted, config, &hdrs), (CHAT, fact), "{name}");
    }
    assert_eq!(
        ask_origin(Some(&no_identity), Some(&owner), &good),
        (CHAT, OwnerToken::NotChecked)
    );
}

/// A missing, group/other-readable, or malformed token file is never owner,
/// even with the right header.
#[test]
fn the_token_file_must_be_usable() {
    let me = tailnet(OWNER, false);
    let good = headers(&[TOKEN]);
    let check = |owner: &OwnerConfig| ask_origin(Some(&me), Some(owner), &good);

    let open = TokenFile::new(0o644);
    assert_eq!(
        check(&open.owner()),
        (CHAT, OwnerToken::Unavailable),
        "0644"
    );
    let group = TokenFile::new(0o640);
    assert_eq!(
        check(&group.owner()),
        (CHAT, OwnerToken::Unavailable),
        "0640"
    );

    let missing = TokenFile::new(0o600);
    std::fs::remove_file(&missing.path).expect("rm");
    assert_eq!(
        check(&missing.owner()),
        (CHAT, OwnerToken::Unavailable),
        "missing"
    );

    let short = TokenFile::new(0o600);
    std::fs::write(&short.path, "short\n").expect("write");
    let short_owner = short.owner();
    assert_eq!(
        ask_origin(Some(&me), Some(&short_owner), &headers(&["short"])),
        (CHAT, OwnerToken::Unavailable),
        "a token under 32 bytes"
    );

    let dir = TokenFile::new(0o600);
    let as_dir = OwnerConfig {
        login: OWNER.to_owned(),
        token_file: dir.path.parent().expect("parent").to_path_buf(),
    };
    assert_eq!(
        check(&as_dir),
        (CHAT, OwnerToken::Unavailable),
        "a directory"
    );
}

fn section(login: Option<&str>, file: Option<&str>) -> AssistantsSection {
    AssistantsSection {
        owner_login: login.map(str::to_owned),
        owner_token_file: file.map(str::to_owned),
    }
}

/// Both keys resolve; each env value, when not blank, wins over its key; `~/`
/// expands against home.
#[test]
fn config_env_overrides_the_file() {
    let home = Path::new("/home/test");
    let both = section(Some(" a@example.com "), Some("~/t/owner-token"));
    let got = OwnerConfig::resolve(None, None, &both, Some(home)).expect("configured");
    assert_eq!(got.login, "a@example.com");
    assert_eq!(got.token_file, home.join("t/owner-token"));

    let got = OwnerConfig::resolve(Some("b@example.com"), Some("/abs/tok"), &both, Some(home))
        .expect("configured");
    assert_eq!(got.login, "b@example.com");
    assert_eq!(got.token_file, Path::new("/abs/tok"));

    let got = OwnerConfig::resolve(Some(" "), Some(""), &both, Some(home)).expect("configured");
    assert_eq!(
        got.login, "a@example.com",
        "a blank env value is no override"
    );
}

/// A missing login, a missing file, a relative path, or `~/` with no home is
/// no owner config.
#[test]
fn config_without_both_values_is_no_owner() {
    let home = Some(Path::new("/home/test"));
    for (login, file, home) in [
        (None, Some("/abs/tok"), home),
        (Some("a@example.com"), None, home),
        (Some("  "), Some("/abs/tok"), home),
        (Some("a@example.com"), Some(" "), home),
        (Some("a@example.com"), Some("relative/tok"), home),
        (Some("a@example.com"), Some("~/tok"), None),
    ] {
        assert_eq!(
            OwnerConfig::resolve(None, None, &section(login, file), home),
            None,
            "{login:?} {file:?} {home:?}"
        );
    }
}

/// #13133: the owner login alone resolves for the plan writes and leaves the
/// ask config off; a blank login is no login.
#[test]
fn config_login_alone_resolves_for_plan_writes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "assistants:\n  owner_login: ' y@example.com '\n").expect("write");
    let got = OwnerConfig::load_settings_at(&path, None, None, None);
    assert_eq!(got.plan_login.as_deref(), Some("y@example.com"));
    assert_eq!(got.ask, None, "an ask still needs the token file");
    std::fs::write(&path, "assistants:\n  owner_login: '  '\n").expect("write");
    assert_eq!(
        OwnerConfig::load_settings_at(&path, None, None, None).plan_login,
        None
    );
    let env = OwnerConfig::load_settings_at(&path, None, Some("e@example.com"), None);
    assert_eq!(env.plan_login.as_deref(), Some("e@example.com"));
}

/// The YAML keys load; an absent file is env-only; a broken file is no owner.
#[test]
fn config_file_round_trip_and_broken_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.yaml");
    assert_eq!(
        OwnerConfig::load_at(&path, None, None, None),
        None,
        "absent"
    );
    let env = OwnerConfig::load_at(&path, None, Some("e@example.com"), Some("/abs/tok"));
    assert_eq!(env.map(|c| c.login).as_deref(), Some("e@example.com"));

    std::fs::write(
        &path,
        "other: 1\nassistants:\n  owner_login: y@example.com\n  owner_token_file: /abs/tok\n",
    )
    .expect("write");
    let got = OwnerConfig::load_at(&path, None, None, None).expect("configured");
    assert_eq!(got.login, "y@example.com");
    assert_eq!(got.token_file, Path::new("/abs/tok"));

    std::fs::write(&path, "assistants: [not, a, map\n").expect("write");
    assert_eq!(
        OwnerConfig::load_at(&path, None, None, None),
        None,
        "broken"
    );
}

/// The config's `Debug` never prints the login.
#[test]
fn config_debug_redacts_the_login() {
    let file = TokenFile::new(0o600);
    let shown = format!("{:?}", file.owner());
    assert!(!shown.contains(OWNER), "{shown}");
}

/// #13461 guard: the console never forwards an ask with no origin. Over every
/// listener mark, owner config and token header the decision can see, the
/// origin is `chat`, never `cli` (#12975), and the owner flag is set only for
/// the owner's node with the token.
#[test]
fn every_console_ask_resolves_to_chat_never_none() {
    let file = TokenFile::new(0o600);
    let open = TokenFile::new(0o644);
    let configs = [
        None,
        Some(file.owner()),
        Some(open.owner()),
        Some(OwnerConfig {
            login: "  ".to_owned(),
            token_file: file.path.clone(),
        }),
    ];
    let marks = [
        None,
        Some(AdmittedBy::Loopback),
        Some(tailnet(OWNER, false)),
        Some(tailnet(OWNER, true)),
        Some(tailnet("other@example.com", false)),
        Some(AdmittedBy::Tailnet {
            peer: "198.51.100.2:5555".parse().expect("addr"),
            identity: None,
        }),
    ];
    let wrong = "f".repeat(TOKEN.len());
    let header_sets = [
        headers(&[]),
        headers(&[TOKEN]),
        headers(&[&wrong]),
        headers(&[TOKEN, TOKEN]),
    ];
    let mut owner_rows = 0;
    for config in &configs {
        for mark in &marks {
            for hdrs in &header_sets {
                let (identity, fact) = ask_origin(mark.as_ref(), config.as_ref(), hdrs);
                assert_eq!(
                    identity.origin(),
                    Some(AskOrigin::Chat),
                    "{mark:?} {config:?} -> {identity:?}"
                );
                if identity.is_owner() {
                    assert_eq!(fact, OwnerToken::Accepted);
                    owner_rows += 1;
                }
            }
        }
    }
    // Only the owner's untagged node, the usable token file and the token.
    assert_eq!(owner_rows, 1);
}

/// #12975: the three identities the console can name, and what each sends:
/// its `origin`, its `owner_channel`, the lowest protocol it may go at, and
/// whether the log and the reply call it the owner's. `cli` is not among
/// them, and neither is the owner flag without `chat`.
#[test]
fn the_ask_identity_is_closed() {
    let rows = [
        (
            AskIdentity::UNNAMED,
            None,
            None,
            MIN_PROTOCOL_VERSION,
            false,
        ),
        (
            AskIdentity::CHAT,
            Some(AskOrigin::Chat),
            None,
            MIN_PROTOCOL_VERSION,
            false,
        ),
        (
            AskIdentity::OWNER_FOR_TESTS,
            Some(AskOrigin::Chat),
            Some(true),
            OWNER_PROTOCOL_VERSION,
            true,
        ),
    ];
    for (identity, origin, flag, floor, owner) in rows {
        assert_eq!(identity.origin(), origin, "{identity:?}");
        assert_eq!(identity.wire_owner_channel(), flag, "{identity:?}");
        assert_eq!(identity.protocol_floor(), floor, "{identity:?}");
        assert_eq!(identity.is_owner(), owner, "{identity:?}");
        // The log line and the reply read the free function; it agrees.
        assert_eq!(is_owner(identity), owner, "{identity:?}");
    }
    assert_eq!((MIN_PROTOCOL_VERSION, OWNER_PROTOCOL_VERSION), (1, 5));
}
