//! `brief_list` unit tests (#12717 PR3a-2); the parity cases are in
//! tests/dashboard_live_views_pr3a2.rs.

use super::{ids_readable, relpath};

#[test]
fn relpath_matches_python() {
    // Values printed by `os.path.relpath(a, b).split(os.sep)`.
    let cases: [(&str, &str, &[&str]); 5] = [
        ("/a/b/c", "/a/b", &["c"]),
        ("/a/x", "/a/b/c", &["..", "..", "x"]),
        ("/a", "/a", &["."]),
        ("/", "/a", &[".."]),
        ("/a/b", "/", &["a", "b"]),
    ];
    for (a, b, want) in cases {
        assert_eq!(relpath(a, b), want, "{a} from {b}");
    }
}

#[test]
fn usable_row_rejects_what_the_listing_cannot_read() {
    // #12717 ruling: these registry rows are skipped, not a 500.
    use crate::writers::brief_ids::usable_row;
    let row = |t: &str| crate::pyjson_load::loads(t).expect("json");
    for ok in [
        r#"{"id": "MB0a01", "for_owner": true}"#,
        r#"{"id": "MB0a01", "project": "p", "path": "a.md", "created": "2026-10-05T08:00:00Z"}"#,
        r#"{"id": "x", "path": "", "created": null, "replaces": ["MB0a02"]}"#,
        r#"{"id": "MB0a01", "replaces": "MB0a02"}"#,
    ] {
        assert!(usable_row(&row(ok)), "{ok}");
    }
    for bad in [
        r#"[1, 2]"#,
        r#"{"project": "p", "path": "a.md"}"#,
        r#"{"id": 5}"#,
        r#"{"id": "brief-001", "project": "p", "path": "a.md"}"#,
        r#"{"id": "hello", "project": "p", "path": "a.md"}"#,
        r#"{"id": "Bzzz", "project": "p", "path": "a.md"}"#,
        r#"{"id": "MB0a01", "path": 5}"#,
        r#"{"id": "MB0a01", "path": "a.md", "created": ["x"]}"#,
        r#"{"id": "MB0a01", "replaces": 7}"#,
    ] {
        assert!(!usable_row(&row(bad)), "{bad}");
    }
}

#[test]
fn ids_readable_rejects_a_row_the_marking_cannot_number() {
    // #12717 ruling 15:39Z: such a file row is skipped, not a 500.
    let row = |t: &str| crate::pyjson_load::loads(t).expect("json");
    for ok in [
        r#"{"path": "a.md", "brief_id": "MB0a01", "replaces": ["MB0a02", "B0003"]}"#,
        r#"{"path": "a.md", "brief_id": null, "replaces": []}"#,
    ] {
        assert!(ids_readable(&row(ok)), "{ok}");
    }
    for bad in [
        r#"{"path": "a.md", "brief_id": "brief-001", "replaces": []}"#,
        r#"{"path": "a.md", "brief_id": "MB0a01", "replaces": ["hello"]}"#,
        r#"{"path": "a.md", "brief_id": 5, "replaces": []}"#,
    ] {
        assert!(!ids_readable(&row(bad)), "{bad}");
    }
}
