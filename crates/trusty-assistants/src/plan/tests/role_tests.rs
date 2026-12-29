//! The plan host role file (#14729), against temporary paths.
//! No test here reads the process environment or the real data directory.
//! Test: this file IS the test.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use crate::plan::role::{
    Adopted, HostRole, ROLE_FILE, RoleRead, path_under, read, write, write_if_missing,
};

#[test]
fn only_prod_and_dev_are_roles() {
    assert_eq!(HostRole::parse("prod"), Some(HostRole::Prod));
    assert_eq!(HostRole::parse("dev"), Some(HostRole::Dev));
    for word in ["Prod", "PROD", "production", "staging", "", " prod"] {
        assert_eq!(HostRole::parse(word), None, "`{word}` is no role");
    }
}

#[test]
fn only_a_prod_role_lets_the_runner_fire() {
    let path = Path::new("/data/trusty-agents/plan-host-role");
    assert_eq!(RoleRead::Set(HostRole::Prod).refusal(path), None);
    for (found, says) in [
        (RoleRead::Set(HostRole::Dev), "plan role is dev"),
        (RoleRead::Missing, "has no plan role"),
        (
            RoleRead::Unknown("staging".to_string()),
            "unknown plan role `staging`",
        ),
    ] {
        let why = found.refusal(path).expect("a refusal");
        assert!(why.contains(says), "{why}");
        assert!(
            why.contains(&path.display().to_string()),
            "names the file: {why}"
        );
    }
}

#[test]
fn a_role_file_is_read_trimmed_and_strict() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join(ROLE_FILE);
    assert_eq!(read(&path).expect("read"), RoleRead::Missing);
    for (text, want) in [
        ("prod\n", RoleRead::Set(HostRole::Prod)),
        ("  dev \n", RoleRead::Set(HostRole::Dev)),
        ("Prod\n", RoleRead::Unknown("Prod".to_string())),
        ("", RoleRead::Unknown(String::new())),
    ] {
        std::fs::write(&path, text).expect("write");
        assert_eq!(read(&path).expect("read"), want, "{text:?}");
    }
}

#[test]
fn the_role_file_follows_the_data_dir_base() {
    let base = Path::new("/tmp/ta-sandbox");
    assert_eq!(
        path_under(Some(base)).expect("path"),
        base.join("trusty-agents").join(ROLE_FILE)
    );
}

#[test]
fn set_replaces_a_role_and_write_if_missing_keeps_it() {
    let base = tempfile::tempdir().expect("base");
    let path = path_under(Some(base.path())).expect("path");
    assert_eq!(write_if_missing(&path).expect("adopt"), Adopted::Written);
    assert_eq!(std::fs::read_to_string(&path).expect("role"), "prod\n");
    let dir = path.parent().expect("data dir");
    let mode = std::fs::metadata(dir).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "the ask sockets' directory stays 0700");

    write(&path, HostRole::Dev).expect("set dev");
    assert_eq!(std::fs::read_to_string(&path).expect("role"), "dev\n");
    assert_eq!(
        write_if_missing(&path).expect("again"),
        Adopted::Kept(RoleRead::Set(HostRole::Dev)),
        "an install never overwrites a role"
    );
    assert_eq!(std::fs::read_to_string(&path).expect("role"), "dev\n");
    assert!(
        !path.with_extension("tmp").exists(),
        "no temporary file left"
    );
}

#[test]
fn an_empty_role_file_is_replaced_by_the_install_write() {
    let base = tempfile::tempdir().expect("base");
    let path = path_under(Some(base.path())).expect("path");
    let dir = path.parent().expect("data dir");
    std::fs::create_dir_all(dir).expect("dir");
    for text in ["", "  \n"] {
        std::fs::write(&path, text).expect("empty");
        assert_eq!(read(&path).expect("read"), RoleRead::Unknown(String::new()));
        assert_eq!(write_if_missing(&path).expect("adopt"), Adopted::Written);
        assert_eq!(std::fs::read_to_string(&path).expect("role"), "prod\n");
    }
    let names: Vec<String> = std::fs::read_dir(dir)
        .expect("list")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, [ROLE_FILE], "no temporary file left");
}
