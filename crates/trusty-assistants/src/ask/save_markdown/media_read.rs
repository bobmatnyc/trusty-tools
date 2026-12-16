//! Reading back an approved project save, `media/<kind>/<doc-id>.md` (#12795).
//!
//! Why: #12795 — a later turn could not open a file the owner approved into
//! the project, so the reply said it was never saved. The read must never
//! open a path the model wrote: only a kind and a doc id are taken from it.
//! What: [`media_name`] parses `media/<kind>/<id>[.md]` or a bare `<id>[.md]`
//! into a validated [`MediaName`] ([`validate_category`], [`validate_doc_id`]).
//! [`locate`] rebuilds the path under the canonical [`project_root`] — the
//! root the save writes under — refuses a `media` or kind directory that is
//! not a plain directory directly under its canonical parent
//! ([`checked_dir_under`]), and refuses anything at the file path but a
//! regular file. [`read`] then opens it with `O_NOFOLLOW | O_NONBLOCK`,
//! re-checks the handle is a regular file and reads at most `cap` bytes.
//! Every refusal returns before any byte is read.
//! Test: `crate::ask::tests::media_reread_tests` — the whole module.

use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use super::category::{DOC_ID_HASH_CHARS, MEDIA_DIR, checked_dir_under, validate_category};

/// Longest doc id accepted: a 60-character slug, `-`, and the hash.
pub const MAX_DOC_ID_CHARS: usize = 80;

/// A validated media file name; every part passed its own rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaName {
    /// `media/<kind>/<id>.md`.
    Path { kind: String, id: String },
    /// `<id>.md` in whichever kind holds it.
    Bare { id: String },
}

impl MediaName {
    /// The name shown to the model: `media/<kind>/<id>.md` or `<id>.md`.
    pub fn label(&self) -> String {
        match self {
            Self::Path { kind, id } => relative(kind, id),
            Self::Bare { id } => format!("{id}.md"),
        }
    }
}

/// Why a media read did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaError {
    /// No file by that name; the relative name only, never a project path.
    NotFound,
    /// Refused for the reason given; the text names no absolute path.
    Refused(String),
}

/// `raw` when it is a doc id, `^[a-z0-9][a-z0-9-]*-[0-9a-f]{8}$`, the shape
/// `category::doc_id` mints.
/// Test: `crate::ask::tests::media_reread_tests::every_unsafe_media_read_is_refused_before_any_read`.
pub fn validate_doc_id(raw: &str) -> Result<&str, String> {
    let slug_ok = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-';
    let hex = |b: &u8| b.is_ascii_digit() || (b'a'..=b'f').contains(b);
    let ok = raw.len() <= MAX_DOC_ID_CHARS
        && raw.len() > DOC_ID_HASH_CHARS + 1
        && raw.rsplit_once('-').is_some_and(|(slug, hash)| {
            !slug.is_empty()
                && slug.as_bytes()[0] != b'-'
                && slug.as_bytes().iter().all(slug_ok)
                && hash.len() == DOC_ID_HASH_CHARS
                && hash.as_bytes().iter().all(hex)
        });
    if ok {
        Ok(raw)
    } else {
        Err(format!(
            "`{}` is not a doc id such as `q4-brief-3fa91c2e`",
            if raw.len() <= MAX_DOC_ID_CHARS {
                raw
            } else {
                "…"
            }
        ))
    }
}

/// The [`MediaName`] `raw` names, or why it names none.
///
/// What: `media/<kind>/<file>` with exactly two parts after `media/`, or a
/// name with no `/` or `\`; `<file>` is a doc id with or without `.md`. An
/// absolute path, a `..` part or any other shape is refused.
/// Test: `crate::ask::tests::media_reread_tests::every_unsafe_media_read_is_refused_before_any_read`.
pub fn media_name(raw: &str) -> Result<MediaName, String> {
    let id_of = |file: &str| -> Result<String, String> {
        let stem = file.strip_suffix(".md").unwrap_or(file);
        validate_doc_id(stem).map(str::to_string)
    };
    if let Some(rest) = raw.strip_prefix(&format!("{MEDIA_DIR}/")) {
        let Some((kind, file)) = rest.split_once('/').filter(|(_, f)| !f.contains('/')) else {
            return Err(format!("give `{MEDIA_DIR}/<kind>/<doc-id>.md`"));
        };
        let kind = validate_category(kind)?;
        return Ok(MediaName::Path {
            kind,
            id: id_of(file)?,
        });
    }
    if raw.contains(['/', '\\']) || Path::new(raw).is_absolute() {
        return Err(format!("give `{MEDIA_DIR}/<kind>/<doc-id>.md` or a doc id"));
    }
    Ok(MediaName::Bare { id: id_of(raw)? })
}

/// `media/<kind>/<id>.md`, the relative name shown to the model.
pub fn relative(kind: &str, id: &str) -> String {
    format!("{MEDIA_DIR}/{kind}/{id}.md")
}

/// `dir` checked as a plain directory under `parent`, or [`MediaError::NotFound`]
/// when nothing is there.
fn existing_dir(dir: &Path, parent: &Path, label: &str) -> Result<PathBuf, MediaError> {
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(MediaError::NotFound),
        Err(e) => Err(MediaError::Refused(format!(
            "`{label}` cannot be checked: {e}"
        ))),
        // #12795: a symlinked `media` or kind directory is never followed.
        Ok(_) => checked_dir_under(dir, parent, label).map_err(MediaError::Refused),
    }
}

/// The relative name and absolute path of `name`'s file under `root`.
///
/// What: `root` must be canonical. A [`MediaName::Bare`] id is looked up in
/// each valid kind directory, sorted; a kind directory that fails the check
/// is skipped there and refused for a [`MediaName::Path`]. The file must be
/// a regular file by `symlink_metadata`: a symlink or FIFO is refused.
/// Test: `crate::ask::tests::media_reread_tests::every_unsafe_media_read_is_refused_before_any_read`.
pub fn locate(root: &Path, name: &MediaName) -> Result<(String, PathBuf), MediaError> {
    let media = existing_dir(&root.join(MEDIA_DIR), root, MEDIA_DIR)?;
    let (kinds, id) = match name {
        MediaName::Path { kind, id } => (vec![kind.clone()], id),
        MediaName::Bare { id } => (kinds_in(&media)?, id),
    };
    let single = matches!(name, MediaName::Path { .. });
    for kind in kinds {
        let label = format!("{MEDIA_DIR}/{kind}");
        let dir = match existing_dir(&media.join(&kind), &media, &label) {
            Ok(dir) => dir,
            Err(e) if single => return Err(e),
            Err(_) => continue,
        };
        let rel = relative(&kind, id);
        let path = dir.join(format!("{id}.md"));
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(MediaError::Refused(format!(
                    "`{rel}` cannot be checked: {e}"
                )));
            }
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(MediaError::Refused(format!(
                    "`{rel}` is not a regular file"
                )));
            }
            Ok(_) => return Ok((rel, path)),
        }
    }
    Err(MediaError::NotFound)
}

/// The valid kind names under the canonical `media`, sorted.
fn kinds_in(media: &Path) -> Result<Vec<String>, MediaError> {
    let entries = std::fs::read_dir(media)
        .map_err(|e| MediaError::Refused(format!("`{MEDIA_DIR}` cannot be listed: {e}")))?;
    let mut kinds: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|k| validate_category(k).is_ok())
        .collect();
    kinds.sort();
    Ok(kinds)
}

/// Read the file [`locate`] found: its relative name, length on disk and at
/// most `cap` bytes.
///
/// What: opens `O_NOFOLLOW | O_NONBLOCK` (a FIFO swapped in never blocks),
/// refuses a handle that is not a regular file, then reads up to `cap`.
/// Test: `crate::ask::tests::media_reread_tests::a_saved_media_file_is_read_back_by_path_in_a_later_turn`.
pub fn read(root: &Path, name: &MediaName, cap: u64) -> Result<(String, u64, Vec<u8>), MediaError> {
    let (rel, path) = locate(root, name)?;
    let refused =
        |e: std::io::Error| MediaError::Refused(format!("`{rel}` could not be read: {e}"));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(refused)?;
    let meta = file.metadata().map_err(refused)?;
    if !meta.is_file() {
        return Err(MediaError::Refused(format!(
            "`{rel}` is not a regular file"
        )));
    }
    let mut bytes = Vec::new();
    file.take(cap).read_to_end(&mut bytes).map_err(refused)?;
    Ok((rel, meta.len(), bytes))
}

/// Whether the cited `path` is `media/<kind>/<id>.md` of a regular file
/// under `root`.
/// Test: `crate::ask::tests::media_reread_tests::a_media_path_saved_in_an_earlier_turn_is_a_resolved_citation`.
pub fn exists(root: &Path, path: &str) -> bool {
    if !path.ends_with(".md") {
        return false;
    }
    match media_name(path) {
        Ok(name @ MediaName::Path { .. }) => locate(root, &name).is_ok(),
        _ => false,
    }
}
