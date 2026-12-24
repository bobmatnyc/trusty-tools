//! `POST /api/media-archive/<id>`: `dashboard_media.archive_media` on the
//! live server (#12717 PR3c-1).
//!
//! Why: the media pane's Archive button moves a file out of the list; the
//! port ([`crate::dashboard::views::media_ids::archive_media`]) existed but
//! the live views answered 404.
//! What: [`archive`] calls the port over the media ids' store, the
//! allowlist, the reader's `_denied`, the archive root and a
//! `%Y%m%dT%H%M%SZ` stamp of the views' clock. The route keeps the Python
//! gate: architect mode and the server-wide Origin check, no CSRF token.
//! A failure answers as the Python server's dispatch does ([`http_error`]):
//! a `ds.StoreError` keeps its status and code, anything else is the
//! route table's 500 with a fixed body. A failed store delete moves the
//! file back (the port).
//! Departure: a `FileNotFoundError` from the move (the file vanished after
//! it resolved) is a 500; the Python answers 404 `missing file: <path>`.
//! Test: `media_archive_moves_the_file_and_frees_the_id`,
//! `media_archive_error_arms` (tests/dashboard_writes_pr3c.rs).
// #12717: PR3c-1, the media archive.

use super::LiveViews;
use crate::dashboard::serve::reader::denied;
use crate::dashboard::serve::seam::ViewError;
use crate::dashboard::views::ViewsError;
use crate::dashboard::views::media_ids::archive_media;

/// A view error as `dashboard-serve.py` answers it: the `ds.StoreError`
/// classes keep their status, code and message; any other class is a 500.
fn http_error(e: &ViewsError) -> ViewError {
    let known = match e.class.as_str() {
        "NotFound" => Some((404, "not_found")),
        "Conflict" => Some((409, "conflict")),
        "StoreError" => Some((400, "invalid_argument")),
        "SchemaInvalid" => Some((400, "schema_invalid")),
        "Unavailable" => Some((503, "unavailable")),
        _ => None,
    };
    match known {
        Some((status, code)) => ViewError::Store {
            status,
            code: code.to_owned(),
            message: e.message.clone(),
        },
        None => ViewError::Failed(format!("{}: {}", e.class, e.message)),
    }
}

/// `time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())` at `now`.
fn stamp(now: f64) -> String {
    crate::classify::alerts::iso(now.floor()).replace(['-', ':'], "")
}

/// Why: `dashboard_media.archive_media(store, server.projects(), id, docs.denied)`.
/// What: the port over the views' media store; the route's 404 outside
/// architect mode comes first (`api.rs`), so a missing store here is the
/// same 404.
/// Test: `media_archive_moves_the_file_and_frees_the_id`, `media_archive_error_arms`.
///
/// # Errors
/// [`http_error`] of the port's error.
pub(super) fn archive(v: &LiveViews, id: &str) -> Result<String, ViewError> {
    let Some(store) = v.briefs.media() else {
        return Err(super::deferred());
    };
    let pairs = v.project_pairs();
    let now = v.now();
    archive_media(store, &pairs, id, &denied, &v.src.archive_root, &|| {
        stamp(now)
    })
    .map_err(|e| http_error(&e))
}

#[cfg(test)]
mod tests {
    use super::{http_error, stamp};
    use crate::dashboard::serve::seam::ViewError;
    use crate::dashboard::views::ViewsError;

    #[test]
    fn stamp_is_the_compact_utc_time() {
        assert_eq!(stamp(1_793_534_400.75), "20261101T120000Z");
    }

    #[test]
    fn only_store_errors_keep_their_status() {
        let e = |c: &str| http_error(&ViewsError::new(c, "m"));
        assert!(matches!(
            e("NotFound"),
            ViewError::Store { status: 404, .. }
        ));
        assert!(matches!(
            e("Conflict"),
            ViewError::Store { status: 409, .. }
        ));
        assert!(matches!(e("PermissionError"), ViewError::Failed(_)));
        assert!(matches!(e("StopIteration"), ViewError::Failed(_)));
    }
}
