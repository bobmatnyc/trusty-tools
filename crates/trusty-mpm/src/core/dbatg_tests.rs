//! Tests for the `mpm.dbatg.*` bodies: `show`'s size warnings (#12622).

use trusty_architect::ledger::LedgerError;
use trusty_architect::ledger::init_store;
use trusty_architect::ledger::rpc::{ShowRequest, StoreRef};

use super::{show, size_warnings};

/// #12622 criterion C: `show` answers `warnings` beside an unchanged `text`:
/// empty at or under the 8 KB bar, the writer's size line past it.
#[test]
fn dbatg_show_carries_size_warnings_beside_unchanged_text() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(tmp.path()).expect("canonical");
    let paths = init_store(
        &root.join("codes.json"),
        &root,
        "pm-a",
        "th",
        "2026-10-21T09:00Z",
        &|_| true,
    )
    .expect("init");
    let body = std::fs::read_to_string(&paths.state)
        .expect("state")
        .trim_end()
        .to_owned();
    assert!(body.len() < 8000, "{body}");
    for brief in [true, false] {
        let req = ShowRequest {
            store: StoreRef {
                project: root.clone(),
                session: "pm-a".into(),
            },
            brief,
        };
        std::fs::write(&paths.state, &body).expect("reset");
        let under = show(&req).expect("show under the bar");
        assert!(under.warnings.is_empty(), "{:?}", under.warnings);
        // Trailing spaces pad the store to 9000 B; JSON ignores them.
        std::fs::write(&paths.state, format!("{body:<9000}")).expect("pad");
        let over = show(&req).expect("show past the bar");
        assert_eq!(over.text, under.text, "brief={brief}: text changed");
        assert_eq!(
            over.warnings,
            vec!["SIZE: state.json 9000 B over the 8192 B bar; run prune".to_owned()]
        );
    }
}

/// #12622 fail-open check: a store `show` could not read stays an error, and
/// a size that cannot be read after a good read is a warning, never an error.
#[test]
fn dbatg_show_fails_open_on_an_unreadable_size_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(tmp.path()).expect("canonical");
    let req = ShowRequest {
        store: StoreRef {
            project: root,
            session: "pm-a".into(),
        },
        brief: true,
    };
    let err = show(&req).expect_err("a missing store answered success");
    assert_eq!(err.code().exit_code(), 2, "{err}");
    let lines = size_warnings(Err(LedgerError::Invalid("gone".into())));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("SIZE: ") && lines[0].contains("gone"), "{lines:?}");
    assert!(size_warnings(Ok(None)).is_empty());
}
