//! What a reinstall keeps from the launch agent file it replaces (#13389).
//! Every path is under a temporary directory; nothing is loaded.
//! Only `install_unit` and `render_unit_plist` are called, so these tests
//! compile against the code before the fix too.
//! Test: this file IS the test.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use crate::plan::agent::{AgentSpec, Unit, install_unit, render_unit_plist};

const BOTH: [Unit; 2] = [Unit::Plan, Unit::Runner];

fn spec(home: &Path) -> AgentSpec {
    AgentSpec {
        ta: PathBuf::from("/opt/new/bin/ta"),
        home: home.to_path_buf(),
        assistants_root: home.join("trusty-agents"),
        data_dir: None,
        tm_socket: None,
    }
}

/// A plist with `env` as the content of its `EnvironmentVariables` dict.
fn plist(env: &str) -> String {
    around(&format!(
        "\t<key>EnvironmentVariables</key>\n\t<dict>\n{env}\t</dict>\n"
    ))
}

/// A plist whose top-level dict holds `entries` between two other keys.
fn around(entries: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n{entries}\t<!-- by hand -->\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/opt/old/bin/ta</string>\n\t</array>\n</dict>\n</plist>\n"
    )
}

fn var(name: &str, value: &str) -> String {
    format!("\t\t<key>{name}</key>\n\t\t<string>{value}</string>\n")
}

/// Put `body` where `unit`'s plist goes.
fn existing(spec: &AgentSpec, unit: Unit, body: impl AsRef<[u8]>) -> PathBuf {
    let path = spec.plist_path_of(unit);
    std::fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
    std::fs::write(&path, body).expect("existing plist");
    path
}

/// Reinstall `unit` over `body`; the new file.
fn reinstall(spec: &AgentSpec, unit: Unit, body: &str) -> String {
    let path = existing(spec, unit, body);
    assert_eq!(install_unit(spec, unit).expect("reinstall"), path);
    std::fs::read_to_string(path).expect("read")
}

fn assert_has(body: &str, name: &str, value: &str) {
    let want = format!("<key>{name}</key><string>{value}</string>\n");
    assert!(body.contains(&want), "missing {want:?} in\n{body}");
}

#[test]
fn a_reinstall_keeps_an_added_variable() {
    for unit in BOTH {
        let home = tempfile::tempdir().expect("home");
        let spec = spec(home.path());
        let old = plist(&(var("HOME", "/old") + &var("TA_ASK_USAGE_LOG", "/logs/usage.jsonl")));
        let body = reinstall(&spec, unit, &old);
        assert_has(&body, "TA_ASK_USAGE_LOG", "/logs/usage.jsonl");
        assert!(body.contains("/opt/new/bin/ta"), "{body}");
        assert!(!body.contains("/opt/old/bin/ta"), "{body}");
        // The kept line is the only difference from a fresh render, and a
        // further reinstall changes nothing.
        let line = "    <key>TA_ASK_USAGE_LOG</key><string>/logs/usage.jsonl</string>\n";
        assert_eq!(body.replace(line, ""), render_unit_plist(&spec, unit));
        let path = install_unit(&spec, unit).expect("again");
        assert_eq!(std::fs::read_to_string(path).expect("read"), body);
    }
}

#[test]
fn owned_values_are_updated_and_stale_ones_dropped() {
    let home = tempfile::tempdir().expect("home");
    let spec = AgentSpec {
        data_dir: Some(home.path().join("data")),
        ..spec(home.path())
    };
    let old: String = [
        "HOME",
        "PATH",
        "TA_ASSISTANTS_DIR",
        "TRUSTY_DATA_DIR_OVERRIDE",
        "TRUSTY_MPM_SOCKET",
        "EXTRA",
    ]
    .iter()
    .map(|name| var(name, "/old"))
    .collect();
    let body = reinstall(&spec, Unit::Plan, &plist(&old));
    let home = home.path().display();
    assert_has(&body, "HOME", &home.to_string());
    assert_has(&body, "PATH", "/opt/new/bin:/usr/bin:/bin");
    assert_has(&body, "TA_ASSISTANTS_DIR", &format!("{home}/trusty-agents"));
    assert_has(&body, "TRUSTY_DATA_DIR_OVERRIDE", &format!("{home}/data"));
    assert!(!body.contains("TRUSTY_MPM_SOCKET"), "stale: {body}");
    assert_has(&body, "EXTRA", "/old");
    assert_eq!(body.matches("/old<").count(), 1, "{body}");
    assert_eq!(body.matches("<key>HOME</key>").count(), 1, "{body}");
}

#[test]
fn an_owned_key_written_with_an_entity_is_still_owned() {
    let home = tempfile::tempdir().expect("home");
    let old = plist(&(var("H&#79;ME", "/old") + &var("P<![CDATA[AT]]>H", "/old")));
    let body = reinstall(&spec(home.path()), Unit::Plan, &old);
    assert!(!body.contains("/old"), "{body}");
}

/// Names and values, as raw XML text, that must be copied unchanged.
const RAW_VALUES: [(&str, &str); 10] = [
    (
        "XML",
        "a &amp;&amp; b &lt;c&gt; &quot;d&quot; &apos;e&apos;",
    ),
    ("SPACES", "  two  inside, two around  "),
    ("UNICODE", "caf\u{e9} \u{65e5}\u{672c} \u{1f511}"),
    ("EMPTY", ""),
    ("REFERENCES", "&#233;&#x1F511;&#10;"),
    // The longest references macOS reads.
    ("LONG_REFERENCES", "&#00000233;&#x0001F511;"),
    ("CDATA", "<![CDATA[</string> & <b>]]>"),
    ("LINES", "one\n\ttwo\n"),
    ("NAME &amp; MORE", "x"),
    ("N&#65;ME<![CDATA[<&]]>", "x"),
];

/// A plist with [`RAW_VALUES`], a `<string/>` and a comment between elements.
fn raw_values_plist() -> String {
    let env: String = RAW_VALUES.iter().map(|(n, v)| var(n, v)).collect();
    plist(&(env + "\t\t<!-- c -->\n\t\t<key>SHORT</key><!-- c -->\n\t\t<string/>\n"))
}

#[test]
fn values_survive_byte_for_byte() {
    let home = tempfile::tempdir().expect("home");
    let old = raw_values_plist();
    let body = reinstall(&spec(home.path()), Unit::Plan, &old);
    for (name, value) in RAW_VALUES {
        assert_has(&body, name, value);
    }
    assert_has(&body, "SHORT", "");
}

/// macOS's own reader accepts what a reinstall writes.
#[cfg(target_os = "macos")]
#[test]
fn plutil_accepts_the_written_file() {
    for unit in BOTH {
        let home = tempfile::tempdir().expect("home");
        let spec = spec(home.path());
        reinstall(&spec, unit, &raw_values_plist());
        let out = std::process::Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(spec.plist_path_of(unit))
            .output()
            .expect("plutil");
        assert!(out.status.success(), "{out:?}");
    }
}

#[test]
fn a_file_without_an_environment_block_is_replaced() {
    for old in [
        around(""),
        around("\t<key>EnvironmentVariables</key>\n\t<dict/>\n"),
    ] {
        let home = tempfile::tempdir().expect("home");
        let spec = spec(home.path());
        assert_eq!(
            reinstall(&spec, Unit::Plan, &old),
            render_unit_plist(&spec, Unit::Plan)
        );
    }
}

/// Install over `body`, which must fail, name the file, show no value and
/// leave the directory as it was.
fn assert_refused(case: &str, unit: Unit, body: &[u8]) {
    let home = tempfile::tempdir().expect("home");
    let spec = spec(home.path());
    let path = existing(&spec, unit, body);
    let err = install_unit(&spec, unit).expect_err(case).to_string();
    assert!(err.contains(&path.display().to_string()), "{case}: {err}");
    assert!(!err.contains("hunter2"), "{case}: {err}");
    assert_eq!(std::fs::read(&path).expect("read"), body, "{case}");
    let left = std::fs::read_dir(path.parent().expect("dir")).expect("list");
    assert_eq!(left.count(), 1, "{case}: a temp file is left");
    assert!(!home.path().join("Library/Logs").exists(), "{case}");
}

#[test]
fn a_file_that_cannot_be_carried_over_stops_the_install() {
    let good = plist(&var("SECRET", "hunter2"));
    let block = |value: &str| around(&format!("<key>EnvironmentVariables</key>{value}"));
    let value = |xml: &str| plist(&format!("<key>SECRET</key>{xml}"));
    let cases: Vec<(&str, Vec<u8>)> = vec![
        // Unreadable as text.
        ("not UTF-8", b"<plist>\xff\xfe</plist>".to_vec()),
        ("binary plist", b"bplist00\xd1\x01\x02".to_vec()),
        (
            "other encoding",
            good.replace("UTF-8", "ISO-8859-1").into_bytes(),
        ),
        // Malformed.
        ("empty file", Vec::new()),
        ("not a plist", b"SECRET=hunter2\n".to_vec()),
        ("cut short", good.as_bytes()[..good.len() - 20].to_vec()),
        ("trailing content", format!("{good}hunter2").into_bytes()),
        (
            "unknown entity",
            value("<string>hunter2&nope;</string>").into(),
        ),
        (
            "bare ampersand",
            value("<string>hunter2 & more</string>").into(),
        ),
        ("unclosed value", value("<string>hunter2").into()),
        (
            "element in a value",
            value("<string><b>hunter2</b></string>").into(),
        ),
        // Refused by macOS inside a key or a string, so never copied.
        (
            "comment in a value",
            value("<string>a<!-- c -->hunter2</string>").into(),
        ),
        (
            "comment ending a value",
            value("<string>hunter2<!-- c --></string>").into(),
        ),
        (
            "comment in a key",
            plist(&var("SEC<!-- c -->RET", "hunter2")).into(),
        ),
        ("upper-case X", value("<string>&#X41;</string>").into()),
        ("surrogate", value("<string>&#xD800;</string>").into()),
        (
            "beyond Unicode",
            value("<string>&#x110000;</string>").into(),
        ),
        // Stricter than macOS, which reads these; XML does not allow them.
        (
            "control character",
            value("<string>a\u{1}b</string>").into(),
        ),
        ("noncharacter", value("<string>a\u{fffe}b</string>").into()),
        ("reference to NUL", value("<string>&#0;</string>").into()),
        (
            "reference with no digits",
            value("<string>&#;</string>").into(),
        ),
        ("key with no value", value("").into()),
        // Well formed, but not a dict of distinct names and strings.
        (
            "block is a string",
            block("<string>hunter2</string>").into(),
        ),
        ("block is an array", block("<array/>").into()),
        ("value is a dict", value("<dict/>").into()),
        ("value is a number", value("<integer>1</integer>").into()),
        ("value is a boolean", value("<true/>").into()),
        (
            "a name twice",
            plist(&var("SECRET", "hunter2").repeat(2)).into(),
        ),
        (
            "two blocks",
            block("<dict/><key>EnvironmentVariables</key><dict/>").into(),
        ),
        ("top level is an array", b"<plist><array/></plist>".to_vec()),
    ];
    for (case, body) in &cases {
        for unit in BOTH {
            assert_refused(case, unit, body);
        }
    }
}

/// macOS reads at most eight digits in a character reference.
#[test]
fn a_reference_with_too_many_digits_stops_the_install() {
    for reference in ["&#x000000041;", "&#000000065;"] {
        let in_value = plist(&var("SECRET", reference));
        assert_refused(reference, Unit::Plan, in_value.as_bytes());
        let in_key = plist(&var(reference, "hunter2"));
        assert_refused(reference, Unit::Runner, in_key.as_bytes());
    }
}

#[test]
fn a_file_without_read_permission_stops_the_install() {
    let home = tempfile::tempdir().expect("home");
    let spec = spec(home.path());
    let old = plist(&var("EXTRA", "x"));
    let path = existing(&spec, Unit::Plan, &old);
    let mode = |bits| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(bits));
    mode(0o000).expect("chmod");
    if std::fs::File::open(&path).is_ok() {
        return; // root reads any file, so there is no such case for it
    }
    let err = install_unit(&spec, Unit::Plan).expect_err("unreadable");
    assert!(err.to_string().contains("com.trusty.assistants.plan.plist"));
    mode(0o600).expect("chmod back");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), old);
}

#[test]
fn a_symlink_is_refused_and_left_alone() {
    let home = tempfile::tempdir().expect("home");
    let spec = spec(home.path());
    let target = home.path().join("elsewhere.plist");
    let old = plist(&var("EXTRA", "x"));
    std::fs::write(&target, &old).expect("target");
    let path = spec.plist_path_of(Unit::Plan);
    std::fs::create_dir_all(path.parent().expect("dir")).expect("mkdir");
    std::os::unix::fs::symlink(&target, &path).expect("symlink");
    let err = install_unit(&spec, Unit::Plan).expect_err("symlink");
    assert!(err.to_string().contains("is a symbolic link"), "{err}");
    assert_eq!(std::fs::read_link(&path).expect("still a link"), target);
    assert_eq!(std::fs::read_to_string(&target).expect("target"), old);
}

#[test]
fn a_kept_mode_is_never_writable_for_group_or_others() {
    for (old, new) in [
        (0o666, 0o644),
        (0o664, 0o644),
        (0o622, 0o600),
        (0o644, 0o644),
        (0o640, 0o640),
    ] {
        let home = tempfile::tempdir().expect("home");
        let spec = spec(home.path());
        let path = existing(&spec, Unit::Plan, plist(&var("EXTRA", "x")));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(old)).expect("chmod");
        install_unit(&spec, Unit::Plan).expect("reinstall");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, new, "{old:o} became {mode:o}");
    }
}

#[test]
fn the_mode_is_kept_and_no_temp_file_is_left() {
    let home = tempfile::tempdir().expect("home");
    let spec = spec(home.path());
    let path = existing(&spec, Unit::Plan, plist(&var("EXTRA", "x")));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    // A leftover temp file that links elsewhere is not written through.
    let other = home.path().join("other");
    std::fs::write(&other, "other").expect("other");
    std::os::unix::fs::symlink(&other, path.with_extension("plist.tmp")).expect("symlink");
    install_unit(&spec, Unit::Plan).expect("reinstall");
    let meta = std::fs::symlink_metadata(&path).expect("meta");
    assert!(meta.is_file());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_to_string(&other).expect("other"), "other");
    let left = std::fs::read_dir(path.parent().expect("dir")).expect("list");
    assert_eq!(left.count(), 1, "no temp file");
}
