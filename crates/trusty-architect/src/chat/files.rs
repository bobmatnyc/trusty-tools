//! `chat_files.py`: reads of the attachments older posts keep in `uploads/`.
//!
//! Why: new uploads go to the blob store ([`super::blobs`]), but posts made
//! before it still name files in `<chat dir>/uploads/`, and the dashboard
//! still serves and re-resolves them.
//! What: [`resolve`] (stored names to `{path, name, size, kind}`), [`read`]
//! (raster images inline, every other file as a download, always with the
//! sandbox CSP), [`kind`] and [`display`]. A name holds no path separator and
//! at most one dot, and the resolved path must sit inside `uploads/`.
//! Not ported: `save` and `safe_name` (no live caller: the dashboard's upload
//! route writes blobs).
//! Test: `chat_files_match_python`.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::store::dollar;
use super::{ChatError, Served, abspath, invalid, served, splitext};
use crate::pystr::{is_digit, is_word};

/// Bytes per file, at most.
pub const MAX_FILE: u64 = 25 << 20;
/// Bytes per post, all files together.
pub const MAX_TOTAL: u64 = 50 << 20;
/// Files per post, at most.
pub const MAX_FILES: usize = 10;
const RASTER: [(&str, &str); 7] = [
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".gif", "image/gif"),
    (".webp", "image/webp"),
    (".bmp", "image/bmp"),
    (".avif", "image/avif"),
];
const TEXT_EXT: &str = "txt md markdown rst log csv tsv json jsonl yaml yml toml ini cfg conf env py pyi js mjs cjs ts tsx \
jsx rs go rb java kt swift c h cc cpp hpp cs php sh bash zsh fish sql html htm css scss xml svg diff patch lock \
gitignore dockerfile makefile tf hcl proto graphql vue svelte";

/// One older attachment: `{path, name, size, kind}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LegacyFile {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub kind: String,
}

/// `<chat dir>/uploads`.
pub fn uploads(d: &Path) -> PathBuf {
    d.join("uploads")
}

/// `image`, `pdf`, `text` or `file`.
pub fn kind(name: &str) -> &'static str {
    let ext = splitext(name).1.to_lowercase();
    if RASTER.iter().any(|(e, _)| *e == ext) {
        "image"
    } else if ext == ".pdf" {
        "pdf"
    } else if TEXT_EXT
        .split_whitespace()
        .any(|e| e == ext.trim_start_matches('.'))
    {
        "text"
    } else {
        "file"
    }
}

/// The stored name without its id prefix (`c123456abcdef-report.pdf` ->
/// `report.pdf`).
pub fn display(name: &str) -> &str {
    name.split_once('-').map_or(name, |(_, rest)| rest)
}

/// `(?:\.[class]{1,10})?$` after position `i`.
fn opt_ext(c: &[char], i: usize, ok: impl Fn(char) -> bool) -> bool {
    match c.get(i) {
        None => true,
        Some('.') => (1..=10).contains(&(c.len() - i - 1)) && c[i + 1..].iter().all(|x| ok(*x)),
        _ => false,
    }
}

/// `NAME_RE`: `^c\d{6}[0-9a-f]{6}-[A-Za-z0-9_-]{1,40}(?:\.[a-z0-9]{1,10})?$`.
fn is_stored_name(s: &str) -> bool {
    dollar(s, |c| {
        if c.len() < 15 || c[0] != 'c' || !c[1..7].iter().all(|x| is_digit(*x)) {
            return false;
        }
        if !c[7..13]
            .iter()
            .all(|x| x.is_ascii_digit() || ('a'..='f').contains(x))
            || c[13] != '-'
        {
            return false;
        }
        let stem = c[14..]
            .iter()
            .take_while(|x| x.is_ascii_alphanumeric() || **x == '_' || **x == '-')
            .count();
        (1..=40).contains(&stem)
            && opt_ext(c, 14 + stem, |x| {
                x.is_ascii_lowercase() || x.is_ascii_digit()
            })
    })
}

/// `SERVE_RE`: `^[\w-]{1,80}(?:\.[A-Za-z0-9]{1,10})?$`.
fn is_serve_name(s: &str) -> bool {
    dollar(s, |c| {
        let stem = c.iter().take_while(|x| is_word(**x) || **x == '-').count();
        (1..=80).contains(&stem) && opt_ext(c, stem, |x| x.is_ascii_alphanumeric())
    })
}

/// The path of `name` in `uploads/`, or `None` when the name or the resolved
/// path is not a plain file there.
fn inside(d: &Path, name: &str) -> Option<PathBuf> {
    if !is_serve_name(name) {
        return None;
    }
    let up = fs::canonicalize(uploads(d)).ok()?;
    let p = up.join(name);
    let st = fs::symlink_metadata(&p).ok()?;
    if st.file_type().is_symlink() || !st.is_file() {
        return None;
    }
    let real = fs::canonicalize(&p).ok()?;
    (real.parent() == Some(up.as_path())).then_some(p)
}

/// A post's older attachments from the stored names its uploads returned.
///
/// # Errors
/// Not a list or over [`MAX_FILES`], an unknown name ([`ChatError::Invalid`]),
/// or over [`MAX_TOTAL`] together ([`ChatError::TooLarge`]).
pub fn resolve(d: &Path, names: Option<&Value>) -> Result<Vec<LegacyFile>, ChatError> {
    let list = match names {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(a)) if a.len() <= MAX_FILES => a,
        Some(_) => {
            return Err(invalid(format!(
                "files must be a list of at most {MAX_FILES} uploaded names"
            )));
        }
    };
    let mut out = Vec::new();
    for n in list {
        let hit = n
            .as_str()
            .filter(|s| is_stored_name(s))
            .and_then(|s| Some((s, inside(d, s)?)));
        let Some((name, p)) = hit else {
            return Err(invalid("unknown attachment; upload it first"));
        };
        out.push(LegacyFile {
            path: abspath(&p)?,
            name: display(name).to_owned(),
            size: fs::metadata(&p)?.len(),
            kind: kind(name).to_owned(),
        });
    }
    if out.iter().map(|f| f.size).sum::<u64>() > MAX_TOTAL {
        return Err(ChatError::TooLarge(format!(
            "attachments over {} MiB together",
            MAX_TOTAL >> 20
        )));
    }
    Ok(out)
}

/// One stored file's bytes and headers, or `None`.
pub fn read(d: &Path, name: &str) -> Option<Served> {
    let p = inside(d, name)?;
    let mut data = Vec::new();
    fs::File::open(p)
        .ok()?
        .take(MAX_FILE + 1)
        .read_to_end(&mut data)
        .ok()?;
    let ext = splitext(name).1.to_lowercase();
    let inline = RASTER.iter().find(|(e, _)| *e == ext).map(|(_, t)| *t);
    Some(served(data, display(name), inline))
}
