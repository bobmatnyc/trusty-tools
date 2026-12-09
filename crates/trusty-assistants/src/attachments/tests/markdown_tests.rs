//! The ask path's markdown write (#12832): name from code, confinement,
//! text only, atomic write, and the listing.
//!
//! Every refusal is asserted twice: the call errs, and nothing outside the
//! session directory changed.

use std::path::Path;

use super::super::markdown::{DEFAULT_STEM, file_name_for};
use super::super::{AttachmentError, MARKDOWN_MEDIA_TYPE, MAX_MARKDOWN_BYTES};
use super::fixture;

const SESSION: &str = "thr_0123456789abcdef";

/// Every entry directly inside `dir`, sorted; empty when it does not exist.
fn entries(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

/// Why: #12832 criterion 8 — a saved file is where the thread's attachments
/// are listed, and listing, reading by id and reading by path return it.
#[test]
fn a_saved_file_is_listed_and_read_back() {
    let (_temp, store) = fixture();
    let body = "# The Blue Shelf\n\nA short teaser.\n";
    let row = store
        .save_markdown(SESSION, Some("Blue Shelf teaser"), body)
        .unwrap();

    let dir = store.root().join(SESSION);
    assert_eq!(row.stored_path, dir.join("blue-shelf-teaser.md"));
    assert_eq!(row.media_type, MARKDOWN_MEDIA_TYPE);
    assert_eq!(row.size, body.len() as u64);
    // Atomic write: only the file and the manifest, no temp file left.
    assert_eq!(entries(&dir), ["blue-shelf-teaser.md", "manifest.json"]);

    let listed = store.list(SESSION).unwrap();
    assert_eq!(listed, vec![row.clone()]);
    let (read_row, bytes) = store.read(SESSION, &row.id).unwrap();
    assert_eq!(read_row, row);
    assert_eq!(bytes, body.as_bytes());
    assert_eq!(std::fs::read_to_string(&row.stored_path).unwrap(), body);

    // A second save of the same title never replaces the first.
    let second = store
        .save_markdown(SESSION, Some("Blue Shelf teaser"), "# Take two\n")
        .unwrap();
    assert_ne!(second.stored_path, row.stored_path);
    assert_eq!(std::fs::read_to_string(&row.stored_path).unwrap(), body);
    assert_eq!(store.list(SESSION).unwrap().len(), 2);
}

/// Why: #12832 — the model supplies at most a title, and no title can name
/// a path: every hostile one lands as one plain `.md` file in the session.
#[test]
fn hostile_titles_stay_inside_the_session() {
    let (temp, store) = fixture();
    let cases = [
        ("../../escape", "escape.md"),
        ("/etc/passwd", "etc-passwd.md"),
        ("a/b\\c", "a-b-c.md"),
        ("..", "note.md"),
        (".hidden", "hidden.md"),
        ("nul\0byte", "nul-byte.md"),
        ("Draft: Ch. 1.5 notes.md", "draft-ch-1-5-notes.md"),
    ];
    for (title, expected) in cases {
        assert_eq!(file_name_for(Some(title)).unwrap(), expected, "{title:?}");
    }
    assert_eq!(file_name_for(None).unwrap(), format!("{DEFAULT_STEM}.md"));
    assert_eq!(file_name_for(Some(&"x".repeat(500))).unwrap().len(), 63);

    let dir = store.root().join(SESSION);
    for (title, _) in cases {
        let row = store.save_markdown(SESSION, Some(title), "# t\n").unwrap();
        assert_eq!(row.stored_path.parent(), Some(dir.as_path()), "{title:?}");
    }
    // Nothing was created beside the attachments root.
    assert_eq!(
        entries(temp.path().canonicalize().unwrap().as_path()),
        ["attachments"]
    );
    assert_eq!(entries(store.root()), [SESSION]);
}

/// Why: #12832 — a session id is code's, but it is still checked: one with a
/// separator, `..` or a root writes nothing anywhere.
#[test]
fn a_session_id_with_separators_writes_nothing() {
    let (temp, store) = fixture();
    for session in ["../outside", "a/b", "/abs", "..", "a\\b", ""] {
        let err = store
            .save_markdown(session, Some("t"), "# t\n")
            .unwrap_err();
        assert!(
            matches!(err, AttachmentError::UnsafeSessionId { .. }),
            "{session:?}: {err}"
        );
    }
    assert!(
        entries(temp.path()).is_empty(),
        "{:?}",
        entries(temp.path())
    );
}

/// Why: #12832 — an existing symlink at the file name, live or dangling, is
/// never written through; the save takes another name in the session.
#[test]
fn an_existing_symlink_is_never_followed() {
    let (temp, store) = fixture();
    let outside = temp.path().canonicalize().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let live = outside.join("live.md");
    std::fs::write(&live, "keep me").unwrap();
    let dir = store.root().join(SESSION);
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&live, dir.join("article.md")).unwrap();
    std::os::unix::fs::symlink(outside.join("dangling.md"), dir.join("teaser.md")).unwrap();

    let article = store
        .save_markdown(SESSION, Some("Article"), "# A\n")
        .unwrap();
    let teaser = store
        .save_markdown(SESSION, Some("Teaser"), "# T\n")
        .unwrap();

    assert_eq!(std::fs::read_to_string(&live).unwrap(), "keep me");
    assert!(!outside.join("dangling.md").exists());
    for row in [&article, &teaser] {
        assert_eq!(row.stored_path.parent(), Some(dir.as_path()));
        let meta = std::fs::symlink_metadata(&row.stored_path).unwrap();
        assert!(meta.file_type().is_file(), "{}", row.stored_path.display());
    }
    assert_ne!(article.stored_path, dir.join("article.md"));
}

/// Why: #12832 — a session directory or manifest that is a symlink is
/// refused before anything is written through it.
#[test]
fn a_symlinked_session_or_manifest_is_refused() {
    let (temp, store) = fixture();
    let outside = temp.path().canonicalize().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(store.root()).unwrap();
    std::os::unix::fs::symlink(&outside, store.root().join("linked")).unwrap();
    let err = store
        .save_markdown("linked", Some("t"), "# t\n")
        .unwrap_err();
    assert!(
        matches!(err, AttachmentError::SymlinkRefused { .. }),
        "{err}"
    );

    let dir = store.root().join(SESSION);
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(outside.join("manifest.json"), dir.join("manifest.json")).unwrap();
    let err = store
        .save_markdown(SESSION, Some("t"), "# t\n")
        .unwrap_err();
    assert!(
        matches!(err, AttachmentError::SymlinkRefused { .. }),
        "{err}"
    );

    assert!(entries(&outside).is_empty(), "{:?}", entries(&outside));
    assert_eq!(entries(&dir), ["manifest.json"]);
}

/// Why: #12832 — text only: binary, image and other-type content, and a
/// title naming another file type, are refused and write nothing.
#[test]
fn binary_image_and_other_types_are_refused() {
    let (_temp, store) = fixture();
    let png = String::from_utf8_lossy(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").to_string();
    let contents = [
        png,
        "text with a NUL \0 byte".to_string(),
        "![hero](data:image/png;base64,iVBORw0KGgo=)".to_string(),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_string(),
        "GIF89a....".to_string(),
        "%PDF-1.7 ...".to_string(),
        "A".repeat(5000),
    ];
    for content in &contents {
        let err = store
            .save_markdown(SESSION, Some("hero"), content)
            .unwrap_err();
        assert!(matches!(err, AttachmentError::NotMarkdown { .. }), "{err}");
        assert!(err.is_client_error());
    }
    for title in ["hero.png", "page.HTML", "photo.jpeg", "data.json"] {
        let err = store
            .save_markdown(SESSION, Some(title), "# ok\n")
            .unwrap_err();
        assert!(
            matches!(err, AttachmentError::NotMarkdown { .. }),
            "{title}: {err}"
        );
    }
    assert!(entries(&store.root().join(SESSION)).is_empty());
}

/// Why: #12832 — the size cap and an empty body refuse before any write.
#[test]
fn oversize_or_empty_content_writes_nothing() {
    let (_temp, store) = fixture();
    let big = "word ".repeat(MAX_MARKDOWN_BYTES as usize / 5 + 1);
    let err = store.save_markdown(SESSION, Some("big"), &big).unwrap_err();
    assert!(matches!(err, AttachmentError::TooLarge { .. }), "{err}");
    let err = store
        .save_markdown(SESSION, Some("blank"), " \n\t")
        .unwrap_err();
    assert!(matches!(err, AttachmentError::NotMarkdown { .. }), "{err}");
    assert!(entries(&store.root().join(SESSION)).is_empty());

    let fits = "word ".repeat(MAX_MARKDOWN_BYTES as usize / 5);
    assert!(store.save_markdown(SESSION, Some("fits"), &fits).is_ok());
}

/// Why: #12832, Dc4 "no image" — SVG markup anywhere in the text is an
/// image and is refused, in any case.
#[test]
fn svg_anywhere_in_the_content_is_refused() {
    let (_temp, store) = fixture();
    for content in [
        "# Hero\n\nIntro text.\n\n<svg viewBox=\"0 0 10 10\"><circle r=\"4\"/></svg>\n",
        "Prose first, then <SVG width=\"1\"></SVG>",
    ] {
        let err = store
            .save_markdown(SESSION, Some("hero"), content)
            .unwrap_err();
        assert!(matches!(err, AttachmentError::NotMarkdown { .. }), "{err}");
    }
    assert!(entries(&store.root().join(SESSION)).is_empty());
}

/// Why: #12832 rung 5 — a corrupt manifest is an error, and the failed save
/// leaves no `.md` file and no temp file behind.
#[test]
fn a_corrupt_manifest_fails_and_leaves_no_file() {
    let (_temp, store) = fixture();
    let dir = store.root().join(SESSION);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("manifest.json"), "{ not json").unwrap();
    let err = store
        .save_markdown(SESSION, Some("article"), "# A\n")
        .unwrap_err();
    assert!(matches!(err, AttachmentError::Manifest { .. }), "{err}");
    assert_eq!(entries(&dir), ["manifest.json"]);
}
