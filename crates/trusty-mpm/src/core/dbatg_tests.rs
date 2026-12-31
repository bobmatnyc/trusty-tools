//! Tests for the `mpm.dbatg.*` bodies: `show`'s size warnings (#12622).

use trusty_architect::ledger::LedgerError;
use trusty_architect::ledger::init_store;
use trusty_architect::ledger::rpc::{ShowRequest, StoreRef};

use super::{show, size_warnings};

/// #12622: `show`, the body the daemon serves as `mpm.dbatg.show`, answers
/// exactly `{text}` on both sides of the 8 KB bar, `text` unchanged; the
/// size warning is computed by the client (`show_with_warnings` for MCP).
#[test]
fn dbatg_show_answers_text_only_on_both_sides_of_the_size_bar() {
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
        let under = serde_json::to_value(show(&req).expect("show under the bar")).expect("json");
        // Trailing spaces pad the store to 9000 B; JSON ignores them.
        std::fs::write(&paths.state, format!("{body:<9000}")).expect("pad");
        let over = serde_json::to_value(show(&req).expect("show past the bar")).expect("json");
        for reply in [&under, &over] {
            let keys: Vec<&str> = reply
                .as_object()
                .expect("object")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys, vec!["text"], "brief={brief}: {reply}");
        }
        assert_eq!(over["text"], under["text"], "brief={brief}: text changed");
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
    assert!(
        lines[0].starts_with("SIZE: ") && lines[0].contains("gone"),
        "{lines:?}"
    );
    assert!(size_warnings(Ok(None)).is_empty());
}
