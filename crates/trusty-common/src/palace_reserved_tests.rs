//! Tests for the reserved palace ids and the root choice (#14581).

use super::*;
use crate::palace_alias::palace_registry_dir_from;
use tempfile::tempdir;

fn seed(root: &Path, id: &str) {
    let dir = root.join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(PALACE_JSON), b"{}").unwrap();
}

/// Why: a reserved name that normalises to something else would never match.
/// Test: itself.
#[test]
fn every_reserved_id_is_a_normalised_valid_id() {
    for id in RESERVED_PALACE_IDS {
        assert_eq!(slugify_string(id), id);
        assert!(crate::palace_id_is_valid(id), "{id}");
    }
}

/// Test: itself.
#[test]
fn every_spelling_of_a_reserved_id_is_refused() {
    for id in RESERVED_PALACE_IDS {
        for spelling in [
            id.to_string(),
            id.to_uppercase(),
            format!(" {id} "),
            format!("_{id}-"),
            format!(".{id}"),
            format!("{id}.git"),
            format!("{id}/inner"),
            format!("..\\{id}"),
        ] {
            let err = check_new_palace_id(&spelling).expect_err(&spelling);
            assert_eq!(err.id, spelling);
            let text = err.to_string();
            assert!(text.contains("is reserved"), "{text}");
            assert!(text.contains("palaces, logs, backups"), "{text}");
        }
    }
}

/// Test: itself.
#[test]
fn ordinary_ids_are_accepted() {
    for id in [
        "personal",
        "palace",
        "acme-palaces",
        "palaces-2",
        "work-logs",
        "blogs",
        "backup",
        "__health_probe__",
        "localLLM",
    ] {
        assert_eq!(check_new_palace_id(id), Ok(()), "{id}");
    }
}

/// Test: itself.
#[test]
fn palace_ids_in_lists_palaces_only() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    seed(root, "b");
    seed(root, "a");
    seed(root, "__health_probe__");
    seed(root, ".trash");
    std::fs::create_dir(root.join("logs")).unwrap();
    std::fs::write(root.join("file"), b"").unwrap();
    assert_eq!(palace_ids_in(root).unwrap(), ["a", "b"]);
    assert!(palace_ids_in(&root.join("absent")).unwrap().is_empty());
}

/// A file where a folder is expected fails to list on every platform and for
/// every user, root included.
/// Test: itself.
#[test]
fn palace_ids_in_reports_an_unreadable_folder() {
    let tmp = tempdir().unwrap();
    let file = tmp.path().join("file");
    std::fs::write(&file, b"").unwrap();
    assert!(palace_ids_in(&file).is_err());
}

/// Why (#14581): the root must stay where the palaces are after a restart.
/// Test: itself.
#[test]
fn a_palace_named_like_the_folder_keeps_the_flat_root() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    seed(root, PALACES_DIR);
    assert_eq!(palace_registry_dir_from(root.into()), root, "alone");
    seed(root, "work-alpha");
    assert_eq!(palace_registry_dir_from(root.into()), root, "with others");
    seed(&root.join(PALACES_DIR), "work-alpha");
    assert_eq!(palace_registry_dir_from(root.into()), root, "both levels");
}

/// Why (#14581): a nested install keeps its root, also with a palace that has
/// the folder's own name, and also when stray files make the folder look like
/// a palace while every palace lies inside it.
/// Test: itself.
#[test]
fn a_nested_install_keeps_its_root() {
    let tmp = tempdir().unwrap();
    let nested = tmp.path().join(PALACES_DIR);
    seed(&nested, "work-alpha");
    seed(&nested, PALACES_DIR);
    assert_eq!(palace_registry_dir_from(tmp.path().into()), nested);
    assert_eq!(palace_layout_problem(&nested), None);
    seed(tmp.path(), PALACES_DIR);
    assert_eq!(palace_registry_dir_from(tmp.path().into()), nested);
}

/// Why: a probe that cannot answer must not move an install to another root.
/// What: a `palace.json` link that points at itself cannot be probed.
/// Test: itself.
#[cfg(unix)]
#[test]
fn an_unreadable_folder_keeps_the_nested_root() {
    let tmp = tempdir().unwrap();
    seed(tmp.path(), "work-alpha");
    let nested = tmp.path().join(PALACES_DIR);
    std::fs::create_dir(&nested).unwrap();
    std::os::unix::fs::symlink(PALACE_JSON, nested.join(PALACE_JSON)).unwrap();
    assert_eq!(palace_registry_dir_from(tmp.path().into()), nested);
}

/// Test: itself.
#[test]
fn a_layout_that_serves_every_palace_has_no_problem() {
    let tmp = tempdir().unwrap();
    assert_eq!(palace_layout_problem(tmp.path()), None, "empty");
    seed(tmp.path(), "work-alpha");
    assert_eq!(palace_layout_problem(tmp.path()), None, "flat");
    seed(tmp.path(), PALACES_DIR);
    assert_eq!(palace_layout_problem(tmp.path()), None, "all on one level");
    let other = tempdir().unwrap();
    std::fs::write(other.path().join(PALACES_DIR), b"").unwrap();
    assert_eq!(palace_layout_problem(other.path()), None, "a plain file");
}

/// Test: itself.
#[test]
fn the_layout_text_names_palaces_inside_the_folder() {
    let tmp = tempdir().unwrap();
    seed(tmp.path(), "work-alpha");
    seed(tmp.path(), PALACES_DIR);
    seed(&tmp.path().join(PALACES_DIR), "work-beta");
    let text = palace_layout_problem(tmp.path()).expect("a problem");
    assert!(text.contains("not served: work-beta"), "{text}");
    assert!(text.contains("stop trusty-memory, move"), "{text}");
}

/// Test: itself.
#[test]
fn the_layout_text_names_a_palace_the_nested_root_leaves_out() {
    let tmp = tempdir().unwrap();
    seed(tmp.path(), PALACES_DIR);
    let nested = tmp.path().join(PALACES_DIR);
    seed(&nested, "work-alpha");
    let text = palace_layout_problem(&nested).expect("a problem");
    assert!(text.contains("\"palaces\" is not served"), "{text}");
    assert!(text.contains("stop trusty-memory"), "{text}");
}

/// Test: itself.
#[cfg(unix)]
#[test]
fn the_layout_check_reports_its_own_failure() {
    let tmp = tempdir().unwrap();
    let folder = tmp.path().join(PALACES_DIR);
    std::fs::create_dir(&folder).unwrap();
    std::os::unix::fs::symlink(PALACE_JSON, folder.join(PALACE_JSON)).unwrap();
    let text = palace_layout_problem(tmp.path()).expect("a problem");
    assert!(text.starts_with("could not check"), "{text}");
}

/// Why (#14581): a nested root leaves out every palace in the data folder, not
/// only one with the id `palaces`.
/// Test: itself.
#[test]
fn a_nested_root_names_every_palace_beside_it() {
    let tmp = tempdir().unwrap();
    let nested = tmp.path().join(PALACES_DIR);
    seed(&nested, "work-new");
    seed(tmp.path(), "work-alpha");
    seed(tmp.path(), "work-beta");
    assert_eq!(palace_registry_dir_from(tmp.path().into()), nested);
    let text = palace_layout_problem(&nested).expect("a problem");
    assert!(text.contains("not served: work-alpha, work-beta"), "{text}");
    assert!(text.contains("stop trusty-memory, move"), "{text}");
    assert!(!text.contains("\"palaces\" is not served"), "{text}");
}

/// Why (#14581): when the data folder cannot be listed, the root choice keeps
/// the nested root, so the layout check must say it could not check, never
/// name `palaces` alone as if the rest were served.
/// What: a palace folder whose `palace.json` link points at itself makes the
/// listing fail for every user, root included.
/// Test: itself.
#[cfg(unix)]
#[test]
fn a_nested_root_that_cannot_list_its_data_folder_could_not_check() {
    let tmp = tempdir().unwrap();
    let nested = tmp.path().join(PALACES_DIR);
    seed(tmp.path(), PALACES_DIR);
    seed(&nested, "work-new");
    seed(tmp.path(), "work-alpha");
    let looped = tmp.path().join("work-beta");
    std::fs::create_dir(&looped).unwrap();
    std::os::unix::fs::symlink(PALACE_JSON, looped.join(PALACE_JSON)).unwrap();
    assert_eq!(palace_registry_dir_from(tmp.path().into()), nested);
    let text = palace_layout_problem(&nested).expect("a problem");
    assert!(text.starts_with("could not check"), "{text}");
}
