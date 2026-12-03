//! `doc_sync.py`: publish markdown masters to Google Docs and pull Doc-side edits back (#12296 W3g).
//!
//! Why: the master stays the source of truth; Doc edits and comments come
//! back as a reviewable change set, and a republish must not destroy
//! unpulled Doc edits. The Drive calls happen elsewhere; this core only
//! reads exports and writes the registry, snapshots and pull files.
//! What: [`DocSync`] holds the data dir (the script's `DOC_SYNC_DIR`, else
//! `<checkout>/local/doc-sync`), the checkout root that relative masters
//! and snapshots resolve against, the clock, and an optional master sink.
//! [`DocSync::register`], [`DocSync::status`],
//! [`DocSync::prepare_publish`] and [`DocSync::record_publish`] live here;
//! the 3-way merge is in [`merge`], `pull` and its report in [`pull`], the
//! command line in [`cli`]. Results are [`PyValue`]s in the script's key
//! order; the CLI prints them as `json.dumps(res, indent=2)`.
//! Shadow: with `master_sink` set, `pull --apply` writes the merged master
//! to `<sink>/<id>.md` and leaves the real master alone (#12296: writes
//! stay off live files until the flip). In shadow mode a doc id that could
//! escape the data dir is refused ([`DocSync::check_id`]).
//! Test: `share_doc_sync_matches_python_goldens`,
//! `doc_sync_apply_with_a_sink_leaves_the_master`.

pub mod cli;
pub mod merge;
pub mod pull;

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use super::{ShareJson, dict_set, sort_keys};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::py_repr;
use crate::pyval::{dumps, get, truthy};
use crate::sha256::sha256_hex;

/// How a `doc_sync.py` call ends when it does not return.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DocSyncError {
    /// `sys.exit(message)`: the text on stderr, exit 1.
    #[error("{0}")]
    Exit(String),
    /// An uncaught exception (the script prints a traceback, exit 1).
    #[error("{kind}: {msg}")]
    Raised {
        /// The exception class, e.g. `FileNotFoundError`.
        kind: &'static str,
        /// `str(exc)`.
        msg: String,
    },
}

/// Shorthand for an uncaught exception.
pub(crate) fn raised(kind: &'static str, msg: impl Into<String>) -> DocSyncError {
    DocSyncError::Raised {
        kind,
        msg: msg.into(),
    }
}

/// `KeyError(key)`.
pub(crate) fn key_error(key: &str) -> DocSyncError {
    raised("KeyError", py_repr(key))
}

type Res<T> = Result<T, DocSyncError>;

/// `os.path.join(a, b)` on strings.
pub(crate) fn join(a: &str, b: &str) -> String {
    if b.starts_with('/') || a.is_empty() {
        b.to_owned()
    } else if a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// `os.path.dirname(p)`.
pub(crate) fn dirname(p: &str) -> &str {
    let Some(i) = p.rfind('/') else {
        return "";
    };
    let head = &p[..=i];
    if head.chars().all(|c| c == '/') {
        head
    } else {
        head.trim_end_matches('/')
    }
}

/// The exception `open()` and friends raise for `e` on `path`.
pub(crate) fn os_error(path: &str, e: &std::io::Error) -> DocSyncError {
    let kind = match e.kind() {
        ErrorKind::NotFound => "FileNotFoundError",
        ErrorKind::PermissionDenied => "PermissionError",
        ErrorKind::IsADirectory => "IsADirectoryError",
        ErrorKind::NotADirectory => "NotADirectoryError",
        _ => "OSError",
    };
    raised(kind, crate::writers::errno_text(e, path))
}

/// `read(path)`: UTF-8 text mode, `\r\n` and `\r` read as `\n`.
pub(crate) fn read(path: &str) -> Res<String> {
    let bytes = fs::read(path).map_err(|e| os_error(path, &e))?;
    let text = String::from_utf8(bytes).map_err(|e| {
        raised(
            "UnicodeDecodeError",
            format!("'utf-8' codec can't decode {path}: {e}"),
        )
    })?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// `open(path, "w").write(text)`.
pub(crate) fn write(path: &str, text: &str) -> Res<()> {
    fs::write(path, text).map_err(|e| os_error(path, &e))
}

/// `os.makedirs(path, exist_ok=True)`.
pub(crate) fn makedirs(path: &str) -> Res<()> {
    fs::create_dir_all(path).map_err(|e| os_error(path, &e))
}

/// `sha256(text)`: hex digest of the UTF-8 text.
pub(crate) fn sha256(text: &str) -> String {
    sha256_hex(text.as_bytes())
}

/// A dict in the given key order.
pub(crate) fn dict(pairs: Vec<(&str, PyValue)>) -> PyValue {
    PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// `PyValue::Str`.
pub(crate) fn s(text: &str) -> PyValue {
    PyValue::Str(text.to_owned())
}

/// `d[key]`, a `KeyError` when absent (or `d` is not a dict).
pub(crate) fn need<'v>(d: &'v PyValue, key: &str) -> Res<&'v PyValue> {
    get(d, key).ok_or_else(|| key_error(key))
}

/// A stored path value; anything but a string is the script's `TypeError`.
pub(crate) fn path_of(v: &PyValue) -> Res<&str> {
    match v {
        PyValue::Str(p) => Ok(p),
        other => Err(raised(
            "TypeError",
            format!(
                "expected str, bytes or os.PathLike object, not {}",
                crate::pyval::type_name(other)
            ),
        )),
    }
}

/// The `doc_sync.py` core over one data dir.
pub struct DocSync<'a> {
    /// `data_dir()`: the registry, snapshots, `out/` and `pulls/` live here.
    pub data_dir: String,
    /// `ROOT`: relative masters and snapshot paths resolve against it.
    pub root: String,
    /// `now_iso()`: the UTC time as `%Y-%m-%dT%H:%M:%SZ`.
    pub now: &'a dyn Fn() -> String,
    /// Shadow mode: `pull --apply` writes `<sink>/<id>.md`, never the master.
    pub master_sink: Option<String>,
}

impl DocSync<'_> {
    /// `resolve_master(path)`: absolute, or relative to the root.
    pub(crate) fn resolve(&self, path: &str) -> String {
        join(&self.root, path)
    }

    fn registry_path(&self) -> String {
        join(&self.data_dir, "registry.json")
    }

    /// `load_registry()`: `{}` when the file is absent.
    pub(crate) fn load_registry(&self) -> Res<PyValue> {
        let p = self.registry_path();
        if !Path::new(&p).exists() {
            return Ok(PyValue::Dict(Vec::new()));
        }
        loads(&read(&p)?).map_err(|e| raised("JSONDecodeError", e.py_str()))
    }

    /// `save_registry(reg)`: sorted keys, indent 2, a final newline.
    pub(crate) fn save_registry(&self, reg: &PyValue) -> Res<()> {
        makedirs(&self.data_dir)?;
        let text = dumps(&sort_keys(reg), Some(2), true) + "\n";
        write(&self.registry_path(), &text)
    }

    /// Why: verbs build `snapshots/<id>`, `out/<id>.docx`, `pulls/<id>-*` and
    /// `<sink>/<id>.md` from the id, so a traversal id escapes the shadow
    /// (#12296). Without a sink the script's behaviour is kept.
    /// What: in shadow mode (`master_sink` set) an [`unsafe_id`] is an `Exit`
    /// refusal. [`DocSync::register`] and [`DocSync::entry`] call it before
    /// any path is built, so every verb is covered.
    /// Test: `doc_sync_shadow_register_refuses_a_traversal_id`,
    /// `doc_sync_shadow_refuses_a_seeded_traversal_id_and_writes_nothing_outside`.
    ///
    /// # Errors
    /// `Exit` for an unsafe id in shadow mode.
    pub(crate) fn check_id(&self, doc_id: &str) -> Res<()> {
        if self.master_sink.is_some() && unsafe_id(doc_id) {
            return Err(DocSyncError::Exit(format!(
                "doc_sync: refusing doc id {}: in shadow mode an id must be non-empty and \
                 hold no '/', '\\', '..' or NUL",
                py_repr(doc_id)
            )));
        }
        Ok(())
    }

    /// `entry(reg, doc_id)`, after [`DocSync::check_id`].
    ///
    /// # Errors
    /// `Exit` for an unsafe id in shadow mode or an unknown id.
    pub(crate) fn entry<'r>(&self, reg: &'r PyValue, doc_id: &str) -> Res<&'r PyValue> {
        self.check_id(doc_id)?;
        if !contains(reg, doc_id)? {
            return Err(DocSyncError::Exit(format!(
                "doc_sync: unknown doc id {}; register it first",
                py_repr(doc_id)
            )));
        }
        need(reg, doc_id)
    }

    /// `base_text(e)`: the Doc text at the last publish, `None` before one.
    pub(crate) fn base_text(&self, e: &PyValue) -> Res<Option<String>> {
        let Some(lp) = get(e, "last_publish").filter(|v| truthy(v)) else {
            return Ok(None);
        };
        let p = path_of(need(lp, "base_snapshot")?)?;
        read(&self.resolve(p)).map(Some)
    }

    /// `register(doc_id, master, gdoc, account, title)`.
    ///
    /// # Errors
    /// `Exit` for an id already registered or a missing master.
    pub fn register(
        &self,
        doc_id: &str,
        master: &str,
        gdoc: &str,
        account: &str,
        title: &str,
    ) -> Res<ShareJson> {
        self.check_id(doc_id)?;
        let mut reg = self.load_registry()?;
        if contains(&reg, doc_id)? {
            return Err(DocSyncError::Exit(format!(
                "doc_sync: {} already registered",
                py_repr(doc_id)
            )));
        }
        if !Path::new(&self.resolve(master)).exists() {
            return Err(DocSyncError::Exit(format!(
                "doc_sync: master not found: {master}"
            )));
        }
        let e = dict(vec![
            ("master", s(master)),
            ("gdoc_id", s(gdoc)),
            ("account", s(account)),
            ("title", s(title)),
            ("last_publish", PyValue::Null),
        ]);
        dict_set(&mut reg, doc_id, e.clone());
        self.save_registry(&reg)?;
        Ok(ShareJson(e))
    }

    /// `status(doc_id, export)`.
    ///
    /// # Errors
    /// `Exit` for an unknown id; a missing file or key as the script raises it.
    pub fn status(&self, doc_id: &str, export: Option<&str>) -> Res<ShareJson> {
        let reg = self.load_registry()?;
        let e = self.entry(&reg, doc_id)?;
        let lp = get(e, "last_publish").cloned().unwrap_or(PyValue::Null);
        let master = read(&self.resolve(path_of(need(e, "master")?)?))?;
        let mut st = dict(vec![
            ("id", s(doc_id)),
            ("published", PyValue::Bool(truthy(&lp))),
            ("master_changed", PyValue::Null),
            ("gdoc_changed", PyValue::Null),
        ]);
        if truthy(&lp) {
            let changed = need(&lp, "master_sha256")? != &s(&sha256(&master));
            dict_set(&mut st, "master_changed", PyValue::Bool(changed));
            dict_set(&mut st, "last_publish_at", need(&lp, "at")?.clone());
            dict_set(
                &mut st,
                "drive_version",
                need(&lp, "drive_version")?.clone(),
            );
            if let Some(export) = export.filter(|x| !x.is_empty()) {
                let base = self.base_text(e)?.unwrap_or_default();
                let same = same_content(&base, &read(export)?);
                dict_set(&mut st, "gdoc_changed", PyValue::Bool(!same));
            }
        }
        Ok(ShareJson(st))
    }

    /// `prepare_publish(doc_id, export, force)`: the pandoc plan, or a refusal.
    ///
    /// # Errors
    /// `Exit` when a published Doc has no export or one that differs from the
    /// base, unless `force`.
    pub fn prepare_publish(
        &self,
        doc_id: &str,
        export: Option<&str>,
        force: bool,
    ) -> Res<ShareJson> {
        let mut reg = self.load_registry()?;
        let e = self.entry(&reg, doc_id)?.clone();
        let master_abs = self.resolve(path_of(need(&e, "master")?)?);
        if get(&e, "last_publish").is_some_and(truthy) && !force {
            let Some(export) = export.filter(|x| !x.is_empty()) else {
                return Err(DocSyncError::Exit(
                    "doc_sync: refusing: pass --export FILE (fresh Doc export) to prove the Doc has no \
                     unpulled edits, or --force"
                        .into(),
                ));
            };
            let base = self.base_text(&e)?.unwrap_or_default();
            if !same_content(&base, &read(export)?) {
                return Err(DocSyncError::Exit(
                    "doc_sync: refusing: the Doc differs from the last-published base (unpulled Doc \
                     edits). Run `pull` first, review, --apply, then publish; or --force to overwrite"
                        .into(),
                ));
            }
        }
        let out = join(&join(&self.data_dir, "out"), &format!("{doc_id}.docx"));
        let cmd: Vec<PyValue> = ["pandoc", "-f", "gfm", "-t", "docx", "-o", &out, &master_abs]
            .iter()
            .map(|a| s(a))
            .collect();
        let pending = dict(vec![
            ("master_sha256", s(&sha256(&read(&master_abs)?))),
            ("out", s(&out)),
            ("at", s(&(self.now)())),
        ]);
        let mut e = e;
        dict_set(&mut e, "pending", pending);
        dict_set(&mut reg, doc_id, e.clone());
        self.save_registry(&reg)?;
        Ok(ShareJson(dict(vec![
            ("out", s(&out)),
            ("pandoc", PyValue::List(cmd)),
            ("gdoc_id", need(&e, "gdoc_id")?.clone()),
            ("account", need(&e, "account")?.clone()),
        ])))
    }

    /// `record_publish(doc_id, drive_version, export, at)`: the new base snapshot.
    ///
    /// # Errors
    /// `Exit` for an unknown id; a missing export as the script raises it
    /// (after it has created the empty `-base.txt`, as the script does).
    pub fn record_publish(
        &self,
        doc_id: &str,
        drive_version: &str,
        export: &str,
        at: Option<&str>,
    ) -> Res<ShareJson> {
        let mut reg = self.load_registry()?;
        let mut e = self.entry(&reg, doc_id)?.clone();
        let master = read(&self.resolve(path_of(need(&e, "master")?)?))?;
        let pend = get(&e, "pending").filter(|v| truthy(v));
        let mut warn = PyValue::Null;
        if let Some(pend) = pend
            && need(pend, "master_sha256")? != &s(&sha256(&master))
        {
            warn = s(
                "master changed between prepare-publish and record-publish; sha recorded is the current one",
            );
        }
        let at = at
            .filter(|a| !a.is_empty())
            .map_or_else(|| (self.now)(), str::to_owned);
        let stamp = at.replace([':', '-'], "");
        let snap_dir = join(&join(&self.data_dir, "snapshots"), doc_id);
        makedirs(&snap_dir)?;
        let snap = join(&snap_dir, &format!("{stamp}-base.txt"));
        // `open(snap, "w")` runs before `read(export)`: a missing export leaves it empty.
        write(&snap, "")?;
        write(&snap, &read(export)?)?;
        write(&join(&snap_dir, &format!("{stamp}-master.md")), &master)?;
        let lp = dict(vec![
            ("at", s(&at)),
            ("drive_version", s(drive_version)),
            ("master_sha256", s(&sha256(&master))),
            ("base_snapshot", s(&snap)),
        ]);
        dict_set(&mut e, "last_publish", lp);
        if let PyValue::Dict(pairs) = &mut e {
            pairs.retain(|(k, _)| k != "pending");
        }
        dict_set(&mut reg, doc_id, e);
        self.save_registry(&reg)?;
        Ok(ShareJson(dict(vec![
            ("base_snapshot", s(&snap)),
            ("warning", warn),
        ])))
    }
}

/// `doc_id in reg`.
fn contains(reg: &PyValue, doc_id: &str) -> Res<bool> {
    match reg {
        PyValue::Dict(pairs) => Ok(pairs.iter().any(|(k, _)| k == doc_id)),
        other => Err(raised(
            "TypeError",
            format!(
                "registry is a {}, not a dict",
                crate::pyval::type_name(other)
            ),
        )),
    }
}

/// An id that cannot name a file: empty, or holding `/`, `\`, `..` or NUL.
fn unsafe_id(doc_id: &str) -> bool {
    doc_id.is_empty() || doc_id.contains(['/', '\\', '\0']) || doc_id.contains("..")
}

/// `same_content(a, b)`: equal comparison forms, line by line.
pub(crate) fn same_content(a: &str, b: &str) -> bool {
    let norms = |t: &str| -> Vec<String> {
        super::normalise::blocks(t)
            .into_iter()
            .map(|b| b.norm)
            .collect()
    };
    norms(a) == norms(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_helpers_follow_os_path() {
        assert_eq!(join("/a", "b"), "/a/b");
        assert_eq!(join("/a/", "b"), "/a/b");
        assert_eq!(join("/a", "/b"), "/b");
        assert_eq!(join("", "b"), "b");
        assert_eq!(dirname("/a/b/c.docx"), "/a/b");
        assert_eq!(dirname("/c"), "/");
        assert_eq!(dirname("c"), "");
    }
}
