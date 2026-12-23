//! `share_links.py`'s legacy import: link records seeded from the older share stores.
//!
//! Why: shares published before the link store exist only in
//! `notion-shares.json` (Notion pages) and `registry.json` (`doc_sync`
//! Google Docs); the first pull of such a master must find them.
//! What: [`LinkStore::legacy_records`] builds one record per master real
//! path from both files (read only, sorted by id, Notion first);
//! [`LinkStore::find`], [`LinkStore::ensure`] and
//! [`LinkStore::import_legacy`] use them. Real paths follow
//! `os.path.realpath`: symlinks resolved, a missing tail kept as written.
//! Known gap: a missing path component followed by `..` is not folded.
//! Test: `share_links_store_matches_python_goldens` (the `legacy-*`,
//! `import-*`, `ensure-*` and `find-*` cases).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::links::{LinkStore, content_hash, target_value};
use super::{ShareError, ShareJson, get_or_null, or, read_text};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{get, py_str, truthy, type_name};

/// `os.path.realpath` for an absolute path.
pub(crate) fn realpath(p: &Path) -> PathBuf {
    if let Ok(c) = fs::canonicalize(p) {
        return c;
    }
    let mut rest = Vec::new();
    let mut cur = p.to_path_buf();
    while let Some(name) = cur.file_name().map(|n| n.to_owned()) {
        rest.push(name);
        cur.pop();
        if let Ok(mut out) = fs::canonicalize(&cur) {
            out.extend(rest.iter().rev());
            return out;
        }
    }
    p.to_path_buf()
}

/// `os.path.join(root, rel)` for `rel` relative: one `/` between them.
fn py_join(root: &Path, rel: &str) -> String {
    let r = root.to_string_lossy();
    if rel.starts_with('/') {
        rel.to_owned()
    } else if r.ends_with('/') {
        format!("{r}{rel}")
    } else {
        format!("{r}/{rel}")
    }
}

/// A stored path value; anything but a string is the script's `TypeError`.
fn path_str(v: &PyValue) -> Result<&str, ShareError> {
    match v {
        PyValue::Str(s) => Ok(s),
        other => Err(ShareError::Type(format!(
            "expected str, bytes or os.PathLike object, not {}",
            type_name(other)
        ))),
    }
}

/// `_read_json(path)`: the file's object; `{}` when absent, not JSON or not an object.
fn read_object(path: &Path) -> Result<Vec<(String, PyValue)>, ShareError> {
    let text = match read_text(path) {
        Ok(Some(t)) => t,
        Ok(None) | Err(ShareError::Value(_)) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    match loads(&text) {
        Ok(PyValue::Dict(mut pairs)) => {
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(pairs)
        }
        _ => Ok(Vec::new()),
    }
}

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

impl LinkStore {
    /// `_real(path)`: `realpath(resolve_master(path))` as text.
    pub(crate) fn real(&self, master: &PyValue) -> Result<String, ShareError> {
        let p = py_join(&self.root, path_str(master)?);
        Ok(realpath(Path::new(&p)).to_string_lossy().into_owned())
    }

    fn record(&self, artifact_id: &str, master: &PyValue, commit: PyValue) -> PyValue {
        PyValue::Dict(vec![
            ("artifact_id".into(), s(artifact_id)),
            ("master_path".into(), master.clone()),
            ("master_commit".into(), commit),
            ("mode".into(), s("linked")),
            ("owner_session".into(), s(&self.default_owner)),
            ("targets".into(), PyValue::List(Vec::new())),
        ])
    }

    /// `gdoc_baseline(lp)`: sync fields from a `doc_sync` `last_publish`; its
    /// read-back export is both the base and the tool's own push.
    ///
    /// # Errors
    /// [`ShareError::Type`] for a non-object `lp` or a non-string snapshot;
    /// a snapshot that exists but cannot be read.
    pub fn gdoc_baseline(&self, lp: &ShareJson) -> Result<ShareJson, ShareError> {
        self.baseline(&lp.0)
            .map(|pairs| ShareJson(PyValue::Dict(pairs)))
    }

    fn baseline(&self, lp: &PyValue) -> Result<Vec<(String, PyValue)>, ShareError> {
        if !matches!(lp, PyValue::Dict(_)) {
            return Err(ShareError::Type(format!(
                "'{}' object has no attribute 'get'",
                type_name(lp)
            )));
        }
        let snap = or(get_or_null(lp, "base_snapshot"), s(""));
        let snap = py_join(&self.root, path_str(&snap)?);
        let hash = match read_text(Path::new(&snap)) {
            Ok(Some(t)) => s(&content_hash(&t)),
            Ok(None) => PyValue::Null,
            Err(e) if Path::new(&snap).exists() => return Err(e),
            Err(_) => PyValue::Null,
        };
        let at = get_or_null(lp, "at");
        Ok(vec![
            ("base_snapshot".into(), s(&snap)),
            ("base_hash".into(), hash.clone()),
            ("last_pushed_hash".into(), hash),
            ("last_pushed_at".into(), at.clone()),
            ("master_hash".into(), get_or_null(lp, "master_sha256")),
            ("baseline_at".into(), at),
        ])
    }

    fn records(&self) -> Result<Vec<(String, PyValue)>, ShareError> {
        let mut by_master: Vec<(String, PyValue)> = Vec::new();
        let mut push = |key: String, fresh: PyValue, target: PyValue| {
            let at = match by_master.iter().position(|(k, _)| *k == key) {
                Some(i) => i,
                None => {
                    by_master.push((key, fresh));
                    by_master.len() - 1
                }
            };
            if let PyValue::Dict(pairs) = &mut by_master[at].1
                && let Some((_, PyValue::List(targets))) =
                    pairs.iter_mut().find(|(k, _)| k == "targets")
            {
                targets.push(target);
            }
        };
        for (doc_id, share) in read_object(&self.data_dir.join("notion-shares.json"))? {
            let (Some(master), Some(page)) = (get(&share, "master"), get(&share, "page_id")) else {
                continue;
            };
            if !truthy(master) || !truthy(page) {
                continue;
            }
            let key = self.real(master)?;
            let fresh = self.record(&doc_id, master, get_or_null(&share, "master_commit"));
            let url = get(&share, "url").cloned().unwrap_or_else(|| s(""));
            let extra = vec![
                (
                    "skip_patterns".into(),
                    or(
                        get_or_null(&share, "skip_patterns"),
                        PyValue::List(Vec::new()),
                    ),
                ),
                (
                    "baseline_at".into(),
                    or(
                        get_or_null(&share, "last_sync"),
                        get_or_null(&share, "published_at"),
                    ),
                ),
                (
                    "last_target_edit".into(),
                    get_or_null(&share, "last_edited_time"),
                ),
            ];
            push(
                key,
                fresh,
                target_value("notion_page", page.clone(), url, extra),
            );
        }
        for (reg_id, e) in read_object(&self.data_dir.join("registry.json"))? {
            let lp = get_or_null(&e, "last_publish");
            let (Some(master), Some(gdoc)) = (get(&e, "master"), get(&e, "gdoc_id")) else {
                continue;
            };
            if !truthy(&lp) || !truthy(master) || !truthy(gdoc) {
                continue;
            }
            let key = self.real(master)?;
            let fresh = self.record(&reg_id, master, PyValue::Null);
            let link = format!("https://docs.google.com/document/d/{}/edit", py_str(gdoc));
            let mut extra = vec![
                ("account".into(), get_or_null(&e, "account")),
                ("registry_id".into(), s(&reg_id)),
            ];
            extra.extend(self.baseline(&lp)?);
            push(
                key,
                fresh,
                target_value("gdoc", gdoc.clone(), s(&link), extra),
            );
        }
        Ok(by_master)
    }

    /// `legacy_records()`: records built from `notion-shares.json` and
    /// `registry.json`, merged by master real path (read only).
    ///
    /// # Errors
    /// A store that cannot be read, a non-string master, an unreadable snapshot.
    pub fn legacy_records(&self) -> Result<Vec<ShareJson>, ShareError> {
        Ok(self
            .records()?
            .into_iter()
            .map(|(_, r)| ShareJson(r))
            .collect())
    }

    /// `find(real_path)`: the artifact whose master is this path, a link
    /// record first, else a legacy share; `None` when neither.
    ///
    /// # Errors
    /// As [`Self::legacy_records`].
    pub fn find(&self, real_path: &Path) -> Result<Option<String>, ShareError> {
        let want = realpath(real_path).to_string_lossy().into_owned();
        for rec in self.load_links()? {
            if self.real(&get_or_null(&rec.0, "master_path"))? == want {
                return Ok(rec.get_str("artifact_id").map(str::to_owned));
            }
        }
        for (key, rec) in self.records()? {
            if key == want {
                return Ok(ShareJson(rec).get_str("artifact_id").map(str::to_owned));
            }
        }
        Ok(None)
    }

    /// `ensure(artifact_id)`: the record, imported from the legacy stores on
    /// first use; a malformed record is never replaced.
    ///
    /// # Errors
    /// [`ShareError::Link`] when malformed or found nowhere; as [`Self::upsert`].
    pub fn ensure(&self, artifact_id: &str) -> Result<ShareJson, ShareError> {
        match self.get(artifact_id) {
            Ok(rec) => return Ok(rec),
            Err(ShareError::Link(m)) if m.contains("malformed") => return Err(ShareError::Link(m)),
            Err(ShareError::Link(_)) => {}
            Err(e) => return Err(e),
        }
        for rec in self.legacy_records()? {
            if rec.get_str("artifact_id") == Some(artifact_id) {
                return self.upsert(&rec);
            }
        }
        Err(ShareError::Link(format!(
            "no link record or legacy share for {}",
            crate::pystr::py_repr(artifact_id)
        )))
    }

    /// `import_legacy()`: a link record for every legacy share not yet
    /// linked; the ids added, in import order.
    ///
    /// # Errors
    /// As [`Self::legacy_records`] and [`Self::upsert`].
    pub fn import_legacy(&self) -> Result<Vec<String>, ShareError> {
        let have: BTreeSet<String> = self.rows()?.into_iter().filter_map(|r| r.aid).collect();
        let mut added = Vec::new();
        for rec in self.legacy_records()? {
            let aid = rec.get_str("artifact_id").unwrap_or_default().to_owned();
            if !have.contains(&aid) {
                self.upsert(&rec)?;
                added.push(aid);
            }
        }
        Ok(added)
    }
}
