//! Unit tests of the `statusline-tee.sh` port's pure parts and cache arms (#12030 P3a).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::*;
use crate::poller::steps::usage::detect_account;

fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
    let map: BTreeMap<String, OsString> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
        .collect();
    move |k: &str| map.get(k).cloned()
}

#[test]
fn payload_of_drops_nul_then_strips_every_trailing_newline() {
    let cases: [(&[u8], &[u8]); 7] = [
        (b"", b""),
        (b"\n\n\n", b""),
        (b"{\"a\":1}\n", b"{\"a\":1}"),
        (b"x\n\n", b"x"),
        (b"a\n\0\n", b"a"),
        (b"a\0b\n", b"ab"),
        (b"x\r\n", b"x\r"),
    ];
    for (raw, want) in cases {
        assert_eq!(payload_of(raw.to_vec()), want, "{raw:?}");
    }
}

#[test]
fn has_rate_limits_is_a_quoted_substring_test() {
    assert!(has_rate_limits(br#"{"rate_limits":{}}"#));
    assert!(has_rate_limits(br#"not json "rate_limits" at all"#));
    assert!(!has_rate_limits(br#"{rate_limits: 1}"#));
    assert!(!has_rate_limits(br#"{"rate_limits_x":1}"#));
    assert!(!has_rate_limits(b""));
}

#[test]
fn paths_follow_the_script_defaults_and_treat_empty_as_unset() {
    let checkout = Path::new("/co");
    let p = Paths::resolve(&env_of(&[("HOME", "/h")]), checkout);
    assert_eq!(p.inbox, PathBuf::from("/co/inbox"));
    assert_eq!(
        p.claude_json,
        PathBuf::from("/h/.trusty-tools/trusty-mpm/claude-config/.claude.json")
    );
    assert_eq!(p.tm, PathBuf::from("/h/.cargo/bin/tm"));
    let empty = [
        ("HOME", "/h"),
        ("SUPERVISOR_INBOX_DIR", ""),
        ("USAGE_CLAUDE_JSON", ""),
        ("CLAUDE_CONFIG_DIR", ""),
        ("TM_BIN", ""),
    ];
    assert_eq!(Paths::resolve(&env_of(&empty), checkout), p);
    let cfg = Paths::resolve(&env_of(&[("CLAUDE_CONFIG_DIR", "/cfg/")]), checkout);
    assert_eq!(cfg.claude_json.as_os_str(), "/cfg//.claude.json");
    let set = Paths::resolve(
        &env_of(&[
            ("SUPERVISOR_INBOX_DIR", "/in"),
            ("USAGE_CLAUDE_JSON", "/c.json"),
            ("CLAUDE_CONFIG_DIR", "/cfg"),
            ("TM_BIN", "/stub/tm"),
        ]),
        checkout,
    );
    assert_eq!(
        (set.inbox, set.claude_json, set.tm),
        ("/in".into(), "/c.json".into(), "/stub/tm".into())
    );
}

/// Architect ruling Q2: with `TM_BIN` unset the binary is
/// `$HOME/.cargo/bin/tm`, an absolute path, never a bare `tm` for a `PATH` lookup.
#[test]
fn default_tm_is_home_cargo_bin_tm_and_never_a_path_lookup() {
    let p = Paths::resolve(
        &env_of(&[("HOME", "/h"), ("PATH", "/stub/bin")]),
        Path::new("/co"),
    );
    assert_eq!(p.tm, PathBuf::from("/h/.cargo/bin/tm"));
    assert!(p.tm.is_absolute());
}

/// Architect ruling Q5: the grep rule as the shell runs it (each row checked
/// against `/usr/bin/grep` and `/usr/bin/sed` in the C locale).
#[test]
fn account_rule_table_matches_the_shell() {
    let rows: [(&str, &str); 11] = [
        (
            "{\n  \"oauthAccount\": {\n    \"emailAddress\": \"owner@example.com\"\n  }\n}\n",
            "owner@example.com",
        ),
        (r#"{"emailAddress" : "space@example.com"}"#, ""),
        (r#"{"emailAddress":""}"#, ""),
        (
            r#"{"a":{"emailAddress":"one@example.com"},"b":{"emailAddress": "two@example.com"}}"#,
            "one@example.com",
        ),
        (
            r#"{"emailAddress":   "many@example.com"}"#,
            "many@example.com",
        ),
        (r#"{"emailAddress":"esc\"aped@example.com"}"#, "esc\\"),
        (
            r#"{"emailAddress": 5, "emailAddress":"late@example.com"}"#,
            "late@example.com",
        ),
        (r#"{"emailAddress":"a: x@example.com"}"#, "a: x@example.com"),
        ("{\"emailAddress\":\"unterminated\n\"}", ""),
        ("{\"emailAddress\":\t\"tab@example.com\"}", ""),
        ("\"emailAddress\":\"open", ""),
    ];
    for (text, want) in rows {
        assert_eq!(account_in(text.as_bytes()), want.as_bytes(), "{text:?}");
    }
    let dir = tempfile::tempdir().unwrap();
    assert!(account(&dir.path().join("missing.json")).is_empty());
    assert!(account(dir.path()).is_empty(), "a directory reads as empty");
}

/// Architect ruling Q5: where the text rule and `detect_account` (the
/// poller's `oauthAccount.emailAddress` JSON read) part ways.
#[test]
fn account_rule_differs_from_detect_account() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".claude.json");
    // A JSON escape the text rule keeps verbatim; built at run time so no
    // tool or editor decodes it.
    let escaped = format!(
        r#"{{"oauthAccount": {{"emailAddress": "a{}u0040example.com"}}}}"#,
        '\\'
    );
    let rows: [(&str, &str, Option<&str>); 4] = [
        (
            r#"{"other": {"emailAddress": "first@example.com"}, "oauthAccount": {"emailAddress": "second@example.com"}}"#,
            "first@example.com",
            Some("second@example.com"),
        ),
        (
            r#"{"emailAddress": "top@example.com"}"#,
            "top@example.com",
            None,
        ),
        (r#"{"oauthAccount": {"emailAddress": ""}}"#, "", None),
        (&escaped, "a\\u0040example.com", Some("a@example.com")),
    ];
    for (text, tee, poller) in rows {
        std::fs::write(&path, text).unwrap();
        assert_eq!(account(&path), tee.as_bytes(), "{text}");
        assert_eq!(detect_account(&path).as_deref(), poller, "{text}");
    }
}

/// Intended divergence: a NUL byte makes BSD grep print `Binary file ...
/// matches`, which the script caches as the account; the port reads the bytes.
#[test]
fn a_claude_json_holding_a_nul_byte_still_yields_the_account() {
    let text = b"{\"x\":1,\0 \"emailAddress\": \"a@example.com\"}\n";
    assert_eq!(account_in(text), b"a@example.com");
}

#[test]
fn write_cache_writes_account_and_payload_and_leaves_no_temp() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(CACHE_NAME), "old\n").unwrap();
    write_cache(dir.path(), 42, b"a@example.com", b"{\"rate_limits\":{}}").unwrap();
    let got = std::fs::read(dir.path().join(CACHE_NAME)).unwrap();
    assert_eq!(got, b"a@example.com\n{\"rate_limits\":{}}\n");
    let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(names.len(), 1, "only the cache is left");
}

#[test]
fn write_cache_error_arms_leave_the_cache_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    assert!(matches!(
        write_cache(&missing, 1, b"", b"p"),
        Err(TeeError::Create { .. })
    ));
    std::fs::create_dir(dir.path().join(format!("{TEMP_PREFIX}2"))).unwrap();
    assert!(matches!(
        write_cache(dir.path(), 2, b"", b"p"),
        Err(TeeError::Create { .. })
    ));
    std::fs::create_dir(dir.path().join(CACHE_NAME)).unwrap();
    std::fs::write(dir.path().join(CACHE_NAME).join("keep"), "k").unwrap();
    assert!(matches!(
        write_cache(dir.path(), 3, b"", b"p"),
        Err(TeeError::Rename { .. })
    ));
    assert!(!dir.path().join(format!("{TEMP_PREFIX}3")).exists());
    assert!(dir.path().join(CACHE_NAME).join("keep").exists());
}

#[test]
fn cache_step_without_rate_limits_touches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        inbox: dir.path().to_path_buf(),
        claude_json: dir.path().join("c.json"),
        tm: dir.path().join("tm"),
    };
    std::fs::write(dir.path().join(CACHE_NAME), "old\n").unwrap();
    cache_step(&paths, 5, b"{\"x\":1}").unwrap();
    assert_eq!(
        std::fs::read(dir.path().join(CACHE_NAME)).unwrap(),
        b"old\n"
    );
}
