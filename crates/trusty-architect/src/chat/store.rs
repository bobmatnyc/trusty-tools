//! `chat_store.py`: the chat dir's record log, write token and image uploads.
//!
//! Why: the dashboard page and the session's delivery loop share no process,
//! so they meet in `<chat dir>/messages.jsonl`; every post, open, target and
//! model switch is one appended line.
//! What: [`append`] (flock, fsync, `json.dumps(ensure_ascii=False)`),
//! [`read_jsonl`] (a torn last line is left for the next read),
//! [`ensure_token`] / [`token_ok`], [`save_upload`] (the older base64 image
//! path), and the record writers [`post_chat`], [`open_thread`],
//! [`set_target`], [`post_model`]. Time and randomness come from a
//! [`ChatEnv`] so a test can pin them.
//! Not ported (no live caller; only the superseded `chat-serve.py` and
//! `chat-channel.py` prototypes): `chat_dir`, `post_verdict`,
//! `channel_status`, and `post_chat`'s outbox queue.
//! Departs from Python (#12280): [`append`] first ends a torn last line with
//! `\n`, so a record written after a failed write is not glued to the
//! fragment and lost; [`ensure_token`] publishes through a temp file and
//! regenerates an empty or short token instead of returning it. Both differ
//! only for a file a failed write already damaged.
//! Test: `chat_store_records_match_python`, `chat_store_token_and_reads`,
//! `chat_append_repairs_torn_tail`, `chat_token_regenerates_empty_file`.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::io::AsRawFd as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use super::blobs::BlobFile;
use super::files::LegacyFile;
use super::{ChatError, abspath, basename, clen, head, invalid, splitext};
use crate::pystr::{is_word, strip};

/// Characters of an owner post's text, at most.
pub const MAX_TEXT: usize = 8000;
/// Bytes of a base64 image upload, at most.
pub const MAX_IMAGE: usize = 10 * 1024 * 1024;
const IMG_EXT: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];
const THREAD_MSG: &str = "thread must be an id like ai-T08 or T99";

/// The clock and the random source behind ids, timestamps and tokens.
pub trait ChatEnv {
    /// The current UTC time (`time.gmtime()`).
    fn now(&self) -> DateTime<Utc>;
    /// Fills `buf` with random bytes (`secrets.token_bytes`).
    fn fill(&self, buf: &mut [u8]) -> std::io::Result<()>;
}

/// The real clock and `/dev/urandom`.
pub struct SystemEnv;

impl ChatEnv for SystemEnv {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
    fn fill(&self, buf: &mut [u8]) -> std::io::Result<()> {
        use std::io::Read as _;
        fs::File::open("/dev/urandom")?.read_exact(buf)
    }
}

/// Python `re.match` with a trailing `$`: the text, or the text without one
/// final newline, passes `ok`.
pub(crate) fn dollar(s: &str, ok: impl Fn(&[char]) -> bool) -> bool {
    let c: Vec<char> = s.chars().collect();
    ok(&c) || (c.last() == Some(&'\n') && ok(&c[..c.len() - 1]))
}

/// `THREAD_RE`: `^[A-Za-z0-9][\w-]{0,31}$`.
pub fn is_thread_id(s: &str) -> bool {
    dollar(s, |c| {
        !c.is_empty()
            && c.len() <= 32
            && c[0].is_ascii_alphanumeric()
            && c[1..].iter().all(|&x| is_word(x) || x == '-')
    })
}

/// `TARGET_RE`: `^[\w.-]{1,64}$`, a tmux session name.
pub fn is_target(s: &str) -> bool {
    dollar(s, |c| {
        (1..=64).contains(&c.len()) && c.iter().all(|&x| is_word(x) || x == '.' || x == '-')
    })
}

/// `now_iso()`: `YYYY-MM-DDTHH:MM:SSZ`.
pub fn now_iso(env: &dyn ChatEnv) -> String {
    env.now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub(crate) fn token_hex(env: &dyn ChatEnv, n: usize) -> std::io::Result<String> {
    let mut buf = vec![0u8; n];
    env.fill(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// `new_id()`: `c` + `HHMMSS` (UTC) + six hex digits.
///
/// # Errors
/// The random source failed.
pub fn new_id(env: &dyn ChatEnv) -> std::io::Result<String> {
    Ok(format!(
        "c{}{}",
        env.now().format("%H%M%S"),
        token_hex(env, 3)?
    ))
}

/// A value inside an ordered record.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum RecVal {
    /// A plain JSON value (strings, numbers, booleans, null).
    V(Value),
    /// A post's attachment list.
    Files(Vec<PostFile>),
    /// The block a post replies to.
    Re(BlockRef),
}

/// One attachment of a post: a blob-store file or an older `uploads/` file.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum PostFile {
    /// `chat_blobs.resolve` output.
    Blob(BlobFile),
    /// `chat_files.resolve` output.
    Legacy(LegacyFile),
}

/// The block a post replies to: `{id, text, cue, path, off}` (il-chat-tree).
#[derive(Debug, Clone, Serialize)]
pub struct BlockRef {
    pub id: String,
    pub text: String,
    pub cue: String,
    pub path: Option<String>,
    pub off: i64,
}

/// A record with the prototype's key order, as written to `messages.jsonl`.
#[derive(Debug, Clone, Default)]
pub struct Rec(pub Vec<(&'static str, RecVal)>);

impl Rec {
    fn s(mut self, k: &'static str, v: &str) -> Self {
        self.0.push((k, RecVal::V(Value::String(v.to_owned()))));
        self
    }
    fn v(mut self, k: &'static str, v: Value) -> Self {
        self.0.push((k, RecVal::V(v)));
        self
    }
    /// The record as an in-memory JSON value.
    ///
    /// # Errors
    /// Serialization failed (it does not for these types).
    pub fn to_value(&self) -> Result<Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

impl Serialize for Rec {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

/// The base of every record: `{id, ts, kind, thread}`.
pub(crate) fn base(env: &dyn ChatEnv, kind: &str, thread: &str) -> Result<Rec, ChatError> {
    Ok(Rec::default()
        .s("id", &new_id(env)?)
        .s("ts", &now_iso(env))
        .s("kind", kind)
        .s("thread", thread))
}

/// `messages.jsonl` under the chat dir.
pub fn messages(d: &Path) -> PathBuf {
    d.join("messages.jsonl")
}

/// Appends one JSON line under an exclusive flock and fsyncs it.
///
/// # Errors
/// The directory, the open, the lock or the write failed.
pub fn append(p: &Path, rec: &Rec) -> Result<(), ChatError> {
    if let Some(dir) = p.parent() {
        fs::create_dir_all(dir)?;
    }
    let line = crate::to_python_json(rec, false)? + "\n";
    let mut f = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(p)?;
    // SAFETY: flock on a descriptor this function owns for the call.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let res = end_line(&mut f)
        .and_then(|()| f.write_all(line.as_bytes()))
        .and_then(|()| f.sync_all());
    // SAFETY: as above; the lock is released before the file closes.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
    Ok(res?)
}

/// Ends a torn last line (a write cut short) with `\n`, so it reads as one
/// skipped line and the next record starts on its own line.
// #12280: departs from `chat_store.py`, which glued the next record to the
// fragment and so lost it.
fn end_line(f: &mut fs::File) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt as _;
    let len = f.metadata()?.len();
    let mut last = [0u8; 1];
    if len > 0 && f.read_at(&mut last, len - 1)? == 1 && last[0] != b'\n' {
        f.write_all(b"\n")?;
    }
    Ok(())
}

/// `(records, end offset)` from byte `offset`; a line without its newline is
/// left for the next read, and a line that is not JSON is skipped.
///
/// # Errors
/// A read failed for a reason other than a missing file.
pub fn read_jsonl(p: &Path, offset: u64) -> Result<(Vec<Value>, u64), ChatError> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut data = Vec::new();
    match fs::File::open(p) {
        Ok(mut f) => {
            f.seek(SeekFrom::Start(offset))?;
            f.read_to_end(&mut data)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), offset)),
        Err(e) => return Err(e.into()),
    }
    let end = data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let out = bytes_lines(&data[..end])
        .filter_map(|ln| serde_json::from_slice(ln).ok())
        .collect();
    Ok((out, offset + end as u64))
}

/// `bytes.splitlines()`: lines split at `\n`, `\r` and `\r\n`.
fn bytes_lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = data;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let i = rest.iter().position(|b| *b == b'\n' || *b == b'\r');
        let (line, skip) = match i {
            Some(i) if rest[i] == b'\r' && rest.get(i + 1) == Some(&b'\n') => (&rest[..i], i + 2),
            Some(i) => (&rest[..i], i + 1),
            None => (rest, rest.len()),
        };
        rest = &rest[skip..];
        Some(line)
    })
}

/// Characters of a generated token (32 random bytes, urlsafe base64).
const TOKEN_LEN: usize = 43;

/// The write token: read it, or write a new one mode 0600 through a fsynced
/// temp file. A missing token is published with a hard link, which fails
/// when another start got there first, so two starts never race to different
/// values; that start's token is read back instead. A token file shorter
/// than a generated token is replaced by rename.
///
/// # Errors
/// The chat dir, the random source, or the token file failed. Never an
/// empty token.
pub fn ensure_token(d: &Path, env: &dyn ChatEnv) -> Result<String, ChatError> {
    let p = d.join("token");
    fs::create_dir_all(d)?;
    // #12280: departs from `chat_store.py`, whose `O_EXCL` create left an
    // empty token when the fill or the write failed; every later call then
    // returned "" as the token. A short token is now regenerated.
    let old = read_token(&p)?;
    if let Some(tok) = old.as_deref().filter(|t| is_token(t)) {
        return Ok(tok.to_owned());
    }
    let mut raw = [0u8; 32];
    env.fill(&mut raw)?;
    let tok = b64_urlsafe(&raw);
    let tmp = write_temp(d, &tok)?;
    let res = if old.is_some() {
        fs::rename(&tmp, &p)
    } else {
        fs::hard_link(&tmp, &p)
    };
    let _ = fs::remove_file(&tmp);
    match res {
        Ok(()) => Ok(tok),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            match read_token(&p)?.filter(|t| is_token(t)) {
                Some(won) => Ok(won),
                None => Err(e.into()),
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn is_token(t: &str) -> bool {
    t.chars().count() >= TOKEN_LEN
}

/// The stripped token file, or `None` when there is none.
fn read_token(p: &Path) -> Result<Option<String>, ChatError> {
    match fs::read_to_string(p) {
        Ok(s) => Ok(Some(strip(&s).to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// `tok\n` in a new mode-0600 temp file in `d`, fsynced; its path.
fn write_temp(d: &Path, tok: &str) -> Result<PathBuf, ChatError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = d.join(format!(".token.{}.{n}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let res = f
        .write_all(format!("{tok}\n").as_bytes())
        .and_then(|()| f.sync_all());
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(tmp)
}

/// `base64.urlsafe_b64encode(raw).rstrip(b"=")`; #12717: shared with the dashboard CSRF token.
pub(crate) fn b64_urlsafe(raw: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in raw.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(A[(n >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}

/// True only for `Bearer <token>` matching exactly, compared in constant time.
pub fn token_ok(header: Option<&str>, token: &str) -> bool {
    let Some(rest) = header.and_then(|h| h.strip_prefix("Bearer ")) else {
        return false;
    };
    if token.is_empty() {
        return false;
    }
    let (a, b) = (strip(rest).as_bytes(), token.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Python `base64.b64decode(s, validate=True)`; `None` where it raises.
pub(crate) fn b64decode_strict(s: &str) -> Option<Vec<u8>> {
    let data = s.trim_end_matches('=');
    let pads = s.len() - data.len();
    let ok = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    if !data.bytes().all(ok) {
        return None;
    }
    // validate=True: the padding must complete the last quad exactly.
    if !matches!((data.len() % 4, pads), (0, 0) | (2, 2) | (3, 1)) {
        return None;
    }
    let val = |b: u8| match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    for chunk in data.as_bytes().chunks(4) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | u32::from(val(*b)) << (18 - 6 * i));
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

/// Decodes a base64 image into `uploads/` and returns its absolute path:
/// image extensions only, at most [`MAX_IMAGE`] bytes.
///
/// # Errors
/// [`ChatError::Invalid`] with the prototype's reason; i/o failures.
pub fn save_upload(
    d: &Path,
    name: &str,
    b64: &str,
    env: &dyn ChatEnv,
) -> Result<String, ChatError> {
    let ext = splitext(name).1.to_lowercase();
    if !IMG_EXT.contains(&ext.as_str()) {
        let shown = if ext.is_empty() { "(none)" } else { &ext };
        return Err(invalid(format!("image type {shown} not allowed")));
    }
    let raw = b64decode_strict(b64).ok_or_else(|| invalid("image is not valid base64"))?;
    if raw.is_empty() || raw.len() > MAX_IMAGE {
        return Err(invalid("image empty or over 10 MiB"));
    }
    let up = d.join("uploads");
    fs::create_dir_all(&up)?;
    let stem: String = splitext(basename(name))
        .0
        .chars()
        .map(|c| if is_word(c) || c == '-' { c } else { '_' })
        .collect();
    let stem = match head(&stem, 40) {
        "" => "image",
        s => s,
    };
    let p = up.join(format!("{}-{stem}{ext}", new_id(env)?));
    // #12280: the image is fsynced before its path is returned; a failed
    // write or sync removes it, so no partial image is left.
    let mut f = fs::File::create(&p)?;
    if let Err(e) = f.write_all(&raw).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&p);
        return Err(e.into());
    }
    Ok(abspath(&p)?)
}

fn check_target(target: Option<&str>) -> Result<Option<&str>, ChatError> {
    match target {
        Some(t) if !is_target(t) => Err(invalid("target must be a tmux session name")),
        Some(t) => Ok(Some(t)),
        None => Ok(None),
    }
}

fn check_thread(thread: &str) -> Result<(), ChatError> {
    if is_thread_id(thread) {
        Ok(())
    } else {
        Err(invalid(THREAD_MSG))
    }
}

/// A base64 image posted from the page: `{name, data}`.
pub struct Image<'a> {
    pub name: &'a str,
    pub data: &'a str,
}

/// An owner post as the dashboard records it (`post_chat(..., outbox=False)`).
pub struct Post<'a> {
    pub thread: &'a str,
    pub text: Option<&'a str>,
    pub image: Option<Image<'a>>,
    pub target: Option<&'a str>,
    pub files: Vec<PostFile>,
    pub re: Option<BlockRef>,
}

/// Records an owner post and returns the record.
///
/// # Errors
/// [`ChatError::Invalid`] in the prototype's order: thread, target, empty
/// post, text over [`MAX_TEXT`], then the image's own checks.
pub fn post_chat(d: &Path, post: Post<'_>, env: &dyn ChatEnv) -> Result<Rec, ChatError> {
    check_thread(post.thread)?;
    let target = check_target(post.target)?;
    let text = post.text.map_or("", strip);
    if text.is_empty() && post.image.is_none() && post.files.is_empty() {
        return Err(invalid("text or image required (or an attached file)"));
    }
    if clen(text) > MAX_TEXT {
        return Err(invalid("text over 8000 characters"));
    }
    let img = match &post.image {
        Some(i) => Value::String(save_upload(d, i.name, i.data, env)?),
        None => Value::Null,
    };
    let mut rec = base(env, "owner", post.thread)?
        .s("text", text)
        .v("image", img);
    if !post.files.is_empty() {
        rec.0.push(("files", RecVal::Files(post.files)));
    }
    if let Some(re) = post.re {
        rec.0.push(("re", RecVal::Re(re)));
    }
    if let Some(t) = target {
        rec = rec.s("target", t);
    }
    append(&messages(d), &rec)?;
    Ok(rec)
}

/// Opens an empty thread (dashboard "new thread"): `(record, created)`. A
/// thread that already has a record is returned as is.
///
/// # Errors
/// A bad thread id or target; i/o failures.
pub fn open_thread(
    d: &Path,
    thread: &str,
    target: Option<&str>,
    env: &dyn ChatEnv,
) -> Result<(Value, bool), ChatError> {
    check_thread(thread)?;
    let target = check_target(target)?;
    let (recs, _) = read_jsonl(&messages(d), 0)?;
    if let Some(old) = recs
        .into_iter()
        .find(|m| super::get_str(m, "thread") == Some(thread))
    {
        return Ok((old, false));
    }
    let mut rec = base(env, "open", thread)?;
    if let Some(t) = target {
        rec = rec.s("target", t);
    }
    append(&messages(d), &rec)?;
    Ok((rec.to_value()?, true))
}

/// Records a switch of a thread's target session.
///
/// # Errors
/// A bad thread id, a bad or missing target; i/o failures.
pub fn set_target(
    d: &Path,
    thread: &str,
    target: Option<&str>,
    env: &dyn ChatEnv,
) -> Result<Rec, ChatError> {
    check_thread(thread)?;
    let t = check_target(target)?.ok_or_else(|| invalid("target required"))?;
    let rec = base(env, "target", thread)?.s("target", t);
    append(&messages(d), &rec)?;
    Ok(rec)
}

/// Records a model switch (`/model <alias>`); `alias` must be in `aliases`.
///
/// # Errors
/// A bad thread id, an alias off the menu, a bad or missing target.
pub fn post_model(
    d: &Path,
    thread: &str,
    alias: &str,
    target: Option<&str>,
    aliases: &[&str],
    by: &str,
    env: &dyn ChatEnv,
) -> Result<Rec, ChatError> {
    check_thread(thread)?;
    if !aliases.contains(&alias) {
        return Err(invalid(format!(
            "model must be one of {}",
            aliases.join(", ")
        )));
    }
    let t = check_target(target)?.ok_or_else(|| invalid("target required"))?;
    let rec = base(env, "model", thread)?
        .s("target", t)
        .s("alias", alias)
        .s("by", by);
    append(&messages(d), &rec)?;
    Ok(rec)
}
