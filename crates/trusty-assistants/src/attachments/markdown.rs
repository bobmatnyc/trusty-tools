//! Markdown the ask path saves into a thread's own file store (#12832).
//!
//! Why: #12832 criteria 7–10 — a writing turn must leave its artifacts where
//! the user can find them. The owner allowed one write on the read-only ask
//! path: markdown text, into the conversation's own folder, at a path the
//! model cannot choose. No image.
//! What: [`AttachmentStore::save_markdown`] takes a session id, an optional
//! title and the text. Code derives the file name ([`file_name_for`]), always
//! `[a-z0-9-]+.md`. [`check_markdown`] and [`MAX_MARKDOWN_BYTES`] run before
//! anything is created. Under the session's manifest lock the bytes go to a
//! fresh temp file in the session directory, which is synced and renamed into
//! place. An existing entry at the name — file or symlink — is never followed
//! or replaced; the write takes `<stem>.<id prefix>.md` instead. A symlinked
//! session directory or manifest is refused. The row lands in the manifest,
//! so [`AttachmentStore::list`] and [`AttachmentStore::read`] return it.
//! #12795: the row records `origin: "assistant"`; only such a row can later
//! be rewritten in place, by `super::revise`, never by this save.
//! Test: `super::tests::markdown_tests`.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use super::error::AttachmentError;
use super::manifest::{ASSISTANT_ORIGIN, Attachment, MANIFEST_FILE, Manifest, Row};
use super::store::{AttachmentStore, hex_digest};

/// Largest markdown file the ask path may save: 256 KiB.
///
/// Why: a long article is about 50 KB of markdown; 256 KiB leaves room for a
/// book chapter and stops a model filling the user's home with a runaway
/// reply.
/// Test: `super::tests::markdown_tests::oversize_or_empty_content_writes_nothing`.
pub const MAX_MARKDOWN_BYTES: u64 = 256 * 1024;

/// The media type recorded for every saved file.
pub const MARKDOWN_MEDIA_TYPE: &str = "text/markdown";

/// The file stem used when the title gives no letters or digits.
pub const DEFAULT_STEM: &str = "note";

/// Most characters of a title kept in the file stem.
const MAX_STEM_CHARS: usize = 60;

/// A run of base64 characters this long is an encoded payload, not prose.
const MAX_BASE64_RUN: usize = 4096;

/// Starts of text that is an image or another document type, lower-cased.
const OTHER_TYPE_STARTS: &[&str] = &["<?xml", "gif87a", "gif89a", "%pdf-"];

/// The file name for `title`: a lower-case `[a-z0-9-]` stem plus `.md`.
///
/// Why: the model supplies at most a title; the name and path come from code
/// (#12832), so no `..`, separator or absolute path can reach the filesystem.
/// What: a trailing `.md` or `.markdown` is dropped; a trailing extension of
/// one to four letters or digits holding a letter (`.png`, `.html`) is
/// `Err`, because the tool saves markdown only. Every run of other characters
/// becomes one `-`; the stem is cut at [`MAX_STEM_CHARS`]; an empty stem is
/// [`DEFAULT_STEM`].
/// Test: `super::tests::markdown_tests::hostile_titles_stay_inside_the_session`,
/// `super::tests::markdown_tests::binary_image_and_other_types_are_refused`.
pub fn file_name_for(title: Option<&str>) -> Result<String, String> {
    let title = title.map(str::trim).unwrap_or_default();
    let stem = match title.rsplit_once('.') {
        Some((stem, ext))
            if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown") =>
        {
            stem
        }
        Some((stem, ext))
            if !stem.is_empty()
                && (1..=4).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic()) =>
        {
            return Err(format!(
                "only markdown can be saved; the title names a `.{ext}` file"
            ));
        }
        _ => title,
    };
    let mut slug = String::new();
    for c in stem.chars() {
        if slug.len() >= MAX_STEM_CHARS {
            break;
        }
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    Ok(format!(
        "{}.md",
        if slug.is_empty() { DEFAULT_STEM } else { slug }
    ))
}

/// `Ok` when `content` is markdown text; the refusal reason otherwise.
///
/// What: refuses blank text; a control character other than tab, newline or
/// carriage return (binary data: every PNG, JPEG and WebP header holds one);
/// a `data:image/` URI; `<svg` anywhere, in any case (an image, Dc4); text
/// starting as XML, GIF or PDF; and a run of
/// [`MAX_BASE64_RUN`] base64 characters (an encoded file).
/// Test: `super::tests::markdown_tests::binary_image_and_other_types_are_refused`,
/// `super::tests::markdown_tests::svg_anywhere_in_the_content_is_refused`.
pub fn check_markdown(content: &str) -> Result<(), String> {
    if content.trim().is_empty() {
        return Err("the content is empty".into());
    }
    if content
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err("the content holds binary data (a control character)".into());
    }
    let lower = content.to_ascii_lowercase();
    if lower.contains("data:image/") || lower.contains("<svg") {
        return Err("the content embeds an image; only text can be saved".into());
    }
    let start = lower.trim_start();
    if OTHER_TYPE_STARTS.iter().any(|s| start.starts_with(s)) {
        return Err("the content is an image or another file type, not markdown".into());
    }
    let mut run = 0;
    for b in content.bytes() {
        run = if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' {
            run + 1
        } else {
            0
        };
        if run >= MAX_BASE64_RUN {
            return Err("the content holds an encoded file, not markdown".into());
        }
    }
    Ok(())
}

impl AttachmentStore {
    /// Save `content` as a markdown file in `session_id`'s directory.
    ///
    /// Why: the ask path's one write (#12832); see the module doc.
    /// What: in order — the session id ([`Self::session_dir`]), the name
    /// ([`file_name_for`]), the size cap, [`check_markdown`]; then the
    /// directory is created and checked for a symlink, the manifest lock is
    /// taken, a free name is chosen, the bytes are written to a temp file and
    /// renamed into place, and the row is recorded. A refusal before the
    /// write leaves the tree unchanged; a failed row removes the new file.
    /// Test: `super::tests::markdown_tests::a_saved_file_is_listed_and_read_back`,
    /// `super::tests::markdown_tests::hostile_titles_stay_inside_the_session`,
    /// `super::tests::markdown_tests::an_existing_symlink_is_never_followed`,
    /// `super::tests::markdown_tests::a_session_id_with_separators_writes_nothing`,
    /// `super::tests::markdown_tests::a_corrupt_manifest_fails_and_leaves_no_file`.
    pub fn save_markdown(
        &self,
        session_id: &str,
        title: Option<&str>,
        content: &str,
    ) -> Result<Attachment, AttachmentError> {
        let session_dir = self.session_dir(session_id)?;
        let name = file_name_for(title).map_err(|reason| AttachmentError::NotMarkdown {
            name: title.unwrap_or_default().to_string(),
            reason,
        })?;
        let size = content.len() as u64;
        if size > MAX_MARKDOWN_BYTES {
            return Err(AttachmentError::TooLarge {
                name,
                size,
                cap: MAX_MARKDOWN_BYTES,
            });
        }
        check_markdown(content).map_err(|reason| AttachmentError::NotMarkdown {
            name: name.clone(),
            reason,
        })?;
        std::fs::create_dir_all(&session_dir).map_err(|source| AttachmentError::Io {
            path: session_dir.clone(),
            source,
        })?;
        refuse_symlink(&session_dir)?;
        refuse_symlink(&session_dir.join(MANIFEST_FILE))?;

        let manifest = Manifest::at(&session_dir, session_id);
        let mut guard = manifest.lock()?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let stored = free_name(&session_dir, &name, &id)?;
        let target = session_dir.join(&stored);
        write_then_rename(&session_dir, &target, &id, content.as_bytes())?;
        let row = manifest.append_row_with(
            &mut guard,
            Row {
                id,
                file_name: name,
                media_type: MARKDOWN_MEDIA_TYPE.to_string(),
                size,
                sha256: hex_digest(content.as_bytes()),
                stored_name: stored,
                created_at: chrono::Utc::now().to_rfc3339(),
                // #12795: only an assistant-written row can be revised in place.
                origin: Some(ASSISTANT_ORIGIN.to_string()),
                updated_at: None,
                revisions: Vec::new(),
            },
        );
        if row.is_err()
            && let Err(e) = std::fs::remove_file(&target)
        {
            tracing::warn!(path = %target.display(), error = %e, "attachments: saved markdown left without a row");
        }
        row
    }
}

/// [`AttachmentError::SymlinkRefused`] when `path` is a symbolic link.
pub(super) fn refuse_symlink(path: &Path) -> Result<(), AttachmentError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(AttachmentError::SymlinkRefused {
            path: path.to_path_buf(),
        }),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(AttachmentError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// `name` when nothing is at it — not even a dangling symlink — else
/// `<stem>.<first 8 of id>.md`; an error when that is taken too.
fn free_name(dir: &Path, name: &str, id: &str) -> Result<String, AttachmentError> {
    let stem = name.strip_suffix(".md").unwrap_or(name);
    for candidate in [name.to_string(), format!("{stem}.{}.md", &id[..8])] {
        let path = dir.join(&candidate);
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Err(source) => return Err(AttachmentError::Io { path, source }),
            Ok(_) => {}
        }
    }
    Err(AttachmentError::Io {
        path: dir.join(name),
        source: std::io::Error::from(std::io::ErrorKind::AlreadyExists),
    })
}

/// Write `bytes` to a new temp file in `dir`, sync it, rename it to `target`.
///
/// What: the temp file is opened create-new with `O_NOFOLLOW`, so it can be
/// neither an existing file nor a symlink. A failure removes it.
pub(super) fn write_then_rename(
    dir: &Path,
    target: &Path,
    id: &str,
    bytes: &[u8],
) -> Result<(), AttachmentError> {
    let temp: PathBuf = dir.join(format!(".save-{id}.tmp"));
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| AttachmentError::Io { path, source }
    };
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .map_err(io(&temp))
        .and_then(|()| std::fs::rename(&temp, target).map_err(io(target)));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}
