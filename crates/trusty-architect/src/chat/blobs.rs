//! `chat_blobs.py`: the chat's private, content-addressed attachment store.
//!
//! Why: a post's files are kept once, by hash, where no static route reaches
//! them; the target session reads them from disk by absolute path.
//! What: [`save`] streams an upload into `blobs/tmp/` (`O_EXCL|O_NOFOLLOW`,
//! 0600) while hashing, then hard-links it to `blobs/sha256/<2 hex>/<64 hex>`
//! (an existing blob is never overwritten); [`resolve`] turns a post's
//! `[{blob, name}]` into attachment records; [`read`] serves one (raster
//! images inline, everything else as a download, the bytes re-hashed);
//! [`wire_lines`] names each file in the typed post. Directories are 0700.
//! Known gap: Python's `os.makedirs(mode=0o700)` gives only the leaf that
//! mode; here every directory it creates gets 0700.
//! Test: `chat_blobs_match_python`, `chat_blob_store_dedupes_and_refuses`.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::store::{ChatEnv, token_hex};
use super::{
    ChatError, Served, abspath, basename, head, invalid, is_category_c, py_str, served, splitext,
};
use crate::pystr::{is_digit, parse_digits, strip};
use crate::sha256::{Sha256, sha256_hex};

/// Files per post, at most.
pub const MAX_FILES: usize = 10;
/// Bytes per post, all files together.
pub const MAX_TOTAL: u64 = 50 << 20;
/// Bytes in the store before an upload is refused.
pub const MAX_DIR: u64 = 2 << 30;
/// The default per-file cap (`CHAT_ATTACH_MAX_BYTES` overrides it).
pub const DEFAULT_FILE: u64 = 25 << 20;
const CHUNK: usize = 1 << 16;
const INLINE: [(&str, &str); 5] = [
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".gif", "image/gif"),
    (".webp", "image/webp"),
];
const TYPES: [(&str, &str); 12] = [
    (".pdf", "application/pdf"),
    (".txt", "text/plain"),
    (".md", "text/markdown"),
    (".csv", "text/csv"),
    (".json", "application/json"),
    (".zip", "application/zip"),
    (".svg", "image/svg+xml"),
    (".html", "text/html"),
    (".htm", "text/html"),
    (".xml", "application/xml"),
    (".bmp", "image/bmp"),
    (".avif", "image/avif"),
];
const TEXT: &str = ".txt .md .csv .tsv .json .jsonl .yaml .yml .toml .log .py .js .ts .rs .go .sh .sql .html .css .xml .svg";

/// One stored attachment: `{blob, name, size, type, kind, path}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlobFile {
    pub blob: String,
    pub name: String,
    pub size: u64,
    #[serde(rename = "type")]
    pub content_type: String,
    pub kind: String,
    pub path: String,
}

/// `<chat dir>/blobs`.
pub fn root(d: &Path) -> PathBuf {
    d.join("blobs")
}

/// The per-file cap: `CHAT_ATTACH_MAX_BYTES` when it is a positive decimal.
pub fn max_file() -> u64 {
    let raw = std::env::var("CHAT_ATTACH_MAX_BYTES").unwrap_or_default();
    let c: Vec<char> = strip(&raw).chars().collect();
    match parse_digits(&c) {
        Some(n) if n > 0 && c.iter().all(|x| is_digit(*x)) => n,
        _ => DEFAULT_FILE,
    }
}

fn mkdir(p: &Path) -> Result<PathBuf, ChatError> {
    DirBuilder::new().recursive(true).mode(0o700).create(p)?;
    let st = fs::symlink_metadata(p)?;
    if st.file_type().is_symlink() || !st.is_dir() {
        return Err(invalid("blob store path is not a directory"));
    }
    if st.mode() & 0o7777 != 0o700 {
        fs::set_permissions(p, fs::Permissions::from_mode(0o700))?;
    }
    Ok(p.to_path_buf())
}

fn is_hex64(h: &str) -> bool {
    h.len() == 64
        && h.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `blobs/sha256/<2 hex>/<hex>` for a 64-hex-digit hash, else `None`.
pub fn blob_path(d: &Path, h: &str) -> Option<PathBuf> {
    // HEX is `^[0-9a-f]{64}$`: Python's `$` also admits one trailing newline,
    // which then names a path no save ever makes, so it is refused here.
    is_hex64(h).then(|| root(d).join("sha256").join(&h[..2]).join(h))
}

/// The display name: basename, category-C characters dropped, stripped, at
/// most 120 characters, `file` when nothing is left.
pub fn clean_name(orig: &str) -> String {
    let swapped = orig.replace('\\', "/");
    let kept: String = basename(&swapped)
        .chars()
        .filter(|c| !is_category_c(*c))
        .collect();
    match head(strip(&kept), 120) {
        "" => "file".to_owned(),
        s => s.to_owned(),
    }
}

/// The content type from the extension only.
pub fn type_of(name: &str) -> &'static str {
    let ext = splitext(name).1.to_lowercase();
    INLINE
        .iter()
        .chain(TYPES.iter())
        .find(|(e, _)| *e == ext)
        .map_or("application/octet-stream", |(_, t)| t)
}

/// `image`, `pdf`, `text` or `file`, for the thread's attachment tiles.
pub fn kind_of(name: &str) -> &'static str {
    let ext = splitext(name).1.to_lowercase();
    if INLINE.iter().any(|(e, _)| *e == ext) {
        "image"
    } else if ext == ".pdf" {
        "pdf"
    } else if TEXT.split(' ').any(|e| e == ext) {
        "text"
    } else {
        "file"
    }
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for e in entries.flatten() {
        let Ok(st) = fs::symlink_metadata(e.path()) else {
            continue;
        };
        total += if st.is_dir() {
            dir_bytes(&e.path())
        } else {
            st.len()
        };
    }
    total
}

/// Stores one upload of `length` bytes from `rfile` by its sha256.
///
/// # Errors
/// [`ChatError::Invalid`] (empty, cut short, a non-file in the slot) or
/// [`ChatError::TooLarge`] (per-file cap, store full), with the prototype's
/// reasons; i/o failures.
pub fn save(
    d: &Path,
    orig: &str,
    rfile: &mut dyn Read,
    length: i64,
    env: &dyn ChatEnv,
) -> Result<BlobFile, ChatError> {
    let cap = max_file();
    if length <= 0 {
        return Err(invalid("empty file"));
    }
    let length = length as u64;
    if length > cap {
        return Err(ChatError::TooLarge(format!("file over {cap} bytes")));
    }
    let r = mkdir(&root(d))?;
    let tmp = mkdir(&r.join("tmp"))?;
    if dir_bytes(&r.join("sha256")) + length > MAX_DIR {
        return Err(ChatError::TooLarge(
            "the chat blob store is full".to_owned(),
        ));
    }
    let part = tmp.join(format!("{}.part", token_hex(env, 8)?));
    let f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&part)?;
    let res = store_part(f, &part, &r, rfile, length);
    let _ = fs::remove_file(&part);
    let (h, final_path) = res?;
    let name = clean_name(orig);
    Ok(BlobFile {
        blob: h,
        size: length,
        content_type: type_of(&name).to_owned(),
        kind: kind_of(&name).to_owned(),
        path: abspath(&final_path)?,
        name,
    })
}

fn store_part(
    mut f: fs::File,
    part: &Path,
    r: &Path,
    rfile: &mut dyn Read,
    length: u64,
) -> Result<(String, PathBuf), ChatError> {
    let (mut hs, mut got, mut buf) = (Sha256::new(), 0u64, vec![0u8; CHUNK]);
    while got < length {
        let want = CHUNK.min((length - got) as usize);
        let n = match rfile.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        f.write_all(&buf[..n])?;
        hs.update(&buf[..n]);
        got += n as u64;
    }
    if got != length {
        return Err(invalid("upload cut short"));
    }
    // #12280: the data is durable before the link publishes it, so a crash
    // never leaves a truncated blob under a valid hash. `save` removes the
    // `.part` on this error as on every other arm.
    f.sync_all()?;
    drop(f);
    let h = hs.hex();
    mkdir(&r.join("sha256"))?;
    let final_path = mkdir(&r.join("sha256").join(&h[..2]))?.join(&h);
    match fs::hard_link(part, &final_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(&final_path)?.is_file() {
                return Err(invalid("blob slot holds a non-file"));
            }
        }
        Err(e) => return Err(e.into()),
    }
    Ok((h, final_path))
}

fn stat_blob(d: &Path, h: Option<&Value>) -> Option<(PathBuf, u64)> {
    let p = blob_path(d, h?.as_str()?)?;
    let st = fs::symlink_metadata(&p).ok()?;
    st.is_file().then_some((p, st.len()))
}

/// A post's attachment records from `[{blob, name}, ...]`.
///
/// # Errors
/// Not a list or over [`MAX_FILES`], an unknown blob
/// ([`ChatError::Invalid`]), or over [`MAX_TOTAL`] together
/// ([`ChatError::TooLarge`]).
pub fn resolve(d: &Path, items: Option<&Value>) -> Result<Vec<BlobFile>, ChatError> {
    let list = match items {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(a)) if a.len() <= MAX_FILES => a,
        Some(_) => {
            return Err(invalid(format!(
                "files must be a list of at most {MAX_FILES} uploads"
            )));
        }
    };
    let mut out = Vec::new();
    for it in list {
        let got = it.as_object().and_then(|_| stat_blob(d, it.get("blob")));
        let Some((p, size)) = got else {
            return Err(invalid("unknown attachment; upload it first"));
        };
        let name = clean_name(&super::str_or_empty(it.get("name")));
        out.push(BlobFile {
            blob: it.get("blob").map(py_str).unwrap_or_default(),
            size,
            content_type: type_of(&name).to_owned(),
            kind: kind_of(&name).to_owned(),
            path: abspath(&p)?,
            name,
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

/// One stored attachment record's bytes and headers, or `None` (no blob, not
/// a regular file, or bytes that do not hash to the record).
pub fn read(d: &Path, f: &Value) -> Option<Served> {
    let h = f.as_object()?.get("blob")?.as_str()?;
    let p = blob_path(d, h)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = Vec::new();
    file.take(max_file().max(MAX_TOTAL) + 1)
        .read_to_end(&mut data)
        .ok()?;
    if sha256_hex(&data) != h {
        return None;
    }
    let name = clean_name(&super::str_or_empty(f.get("name")));
    let ext = splitext(&name).1.to_lowercase();
    let inline = INLINE.iter().find(|(e, _)| *e == ext).map(|(_, t)| *t);
    Some(served(data, &name, inline))
}

/// One `attachment: <path> · <name> · <type> · <n> bytes` line per blob file.
pub fn wire_lines(files: &[Value]) -> Vec<String> {
    files
        .iter()
        .filter(|f| f.is_object() && super::truthy(f.get("blob")) && super::truthy(f.get("path")))
        .map(|f| {
            let s = |k: &str| f.get(k).map(py_str).unwrap_or_else(|| "None".to_owned());
            let name = s("name");
            let ty = if super::truthy(f.get("type")) {
                s("type")
            } else {
                type_of(&name).to_owned()
            };
            format!(
                "attachment: {} · {name} · {ty} · {} bytes",
                s("path"),
                s("size")
            )
        })
        .collect()
}
