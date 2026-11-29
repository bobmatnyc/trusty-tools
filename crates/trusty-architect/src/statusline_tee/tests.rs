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

/// Writes `text` as the install file under `home`, at the resolver's own path.
fn write_install_file(home: &Path, text: &str) {
    let file = crate::install_paths::install_file_path(home);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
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
        Some(PathBuf::from(
            "/h/.trusty-tools/trusty-mpm/claude-config/.claude.json"
        ))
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
    assert_eq!(cfg.claude_json, Some("/cfg//.claude.json".into()));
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
        ("/in".into(), Some("/c.json".into()), "/stub/tm".into())
    );
}

/// Architect ruling (#12030 P3a, option 1): with `USAGE_CLAUDE_JSON` and
/// `CLAUDE_CONFIG_DIR` unset and no install-paths override, the path is the
/// frozen script's `$HOME/.trusty-tools/trusty-mpm/claude-config/.claude.json`,
/// byte for byte. A `HOME` with a trailing `/` is the one textual divergence:
/// the script keeps `//`, `Path::join` does not (the same file).
#[test]
fn default_claude_json_is_the_scripts_path_for_a_plain_home() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path().to_str().unwrap();
    let p = Paths::resolve(&env_of(&[("HOME", h)]), Path::new("/co"));
    let script = format!("{h}/.trusty-tools/trusty-mpm/claude-config/.claude.json");
    assert_eq!(p.claude_json, Some(PathBuf::from(script)));
    let slash = format!("{h}/");
    let p = Paths::resolve(&env_of(&[("HOME", &slash)]), Path::new("/co"));
    let joined = format!("{h}/.trusty-tools/trusty-mpm/claude-config/.claude.json");
    assert_eq!(p.claude_json, Some(PathBuf::from(joined)));
}

/// Divergence: `TRUSTY_MPM_CONFIG_DIR` and `install.toml` `config_dir` move
/// the default (the script reads neither); `USAGE_CLAUDE_JSON` >
/// `CLAUDE_CONFIG_DIR` > the default still holds over both.
#[test]
fn default_claude_json_follows_install_paths_overrides() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path().to_str().unwrap();
    let tail = ".trusty-tools/trusty-mpm/claude-config/.claude.json";
    let resolve = |pairs: &[(&str, &str)]| Paths::resolve(&env_of(pairs), Path::new("/co"));
    let env_rung = resolve(&[("HOME", h), ("TRUSTY_MPM_CONFIG_DIR", "/alt")]);
    assert_eq!(env_rung.claude_json, Some(Path::new("/alt").join(tail)));
    write_install_file(home.path(), "config_dir = \"/inst\"\n");
    let file_rung = resolve(&[("HOME", h)]);
    assert_eq!(file_rung.claude_json, Some(Path::new("/inst").join(tail)));
    let cfg = resolve(&[
        ("HOME", h),
        ("TRUSTY_MPM_CONFIG_DIR", "/alt"),
        ("CLAUDE_CONFIG_DIR", "/cfg"),
    ]);
    assert_eq!(cfg.claude_json, Some("/cfg/.claude.json".into()));
    let usage = resolve(&[
        ("HOME", h),
        ("TRUSTY_MPM_CONFIG_DIR", "/alt"),
        ("CLAUDE_CONFIG_DIR", "/cfg"),
        ("USAGE_CLAUDE_JSON", "/u.json"),
    ]);
    assert_eq!(usage.claude_json, Some("/u.json".into()));
}

/// Fail-open: no `HOME`, an empty `HOME`, a relative `TRUSTY_MPM_CONFIG_DIR`
/// or a broken `install.toml` leave no default path, so the account is empty.
#[test]
fn an_unresolvable_claude_config_leaves_no_claude_json() {
    let co = Path::new("/co");
    assert_eq!(Paths::resolve(&env_of(&[]), co).claude_json, None);
    assert_eq!(
        Paths::resolve(&env_of(&[("HOME", "")]), co).claude_json,
        None
    );
    let relative = [("HOME", "/h"), ("TRUSTY_MPM_CONFIG_DIR", "rel")];
    assert_eq!(Paths::resolve(&env_of(&relative), co).claude_json, None);
    let home = tempfile::tempdir().unwrap();
    write_install_file(home.path(), "[broken\n");
    let h = home.path().to_str().unwrap();
    assert_eq!(
        Paths::resolve(&env_of(&[("HOME", h)]), co).claude_json,
        None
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
        claude_json: Some(dir.path().join("c.json")),
        tm: dir.path().join("tm"),
    };
    std::fs::write(dir.path().join(CACHE_NAME), "old\n").unwrap();
    cache_step(&paths, 5, b"{\"x\":1}").unwrap();
    assert_eq!(
        std::fs::read(dir.path().join(CACHE_NAME)).unwrap(),
        b"old\n"
    );
}
