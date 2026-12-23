//! `share_links.py`: the per-artifact link record store (#10891).
//!
//! Why: a markdown master can have several published copies (a Notion page,
//! a Google Doc), each with its own sync state; the share poller and the
//! dashboard reader read and rewrite one JSONL store under one lock.
//! What: [`LinkStore`] over `<data dir>/share-links.jsonl` (`DOC_SYNC_DIR`,
//! else `<checkout>/local/doc-sync`). A malformed line is kept verbatim on
//! rewrite and its artifact refuses every operation; a rewritten record is
//! `json.dumps(sort_keys=True)`. Writes hold `flock` on `share-links.lock`
//! and replace the file through `share-links.jsonl.tmp`. The legacy import
//! lives in [`crate::share::legacy`].
//! Test: `share_links_store_matches_python_goldens`.

use std::path::{Path, PathBuf};

use super::{ShareError, ShareJson, dict_set, lock, read_text, replace_file, sort_keys};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{py_repr, strip};
use crate::pyval::{dumps, get, repr};
use crate::sha256::sha256_hex;

const KINDS: [&str; 3] = ["notion_page", "gdoc", "slack_canvas"];
const STATES: [&str; 4] = ["ok", "unverified", "conflict", "error"];
const MODES: [&str; 2] = ["linked", "oneoff"];
const REQUIRED: [&str; 5] = [
    "artifact_id",
    "master_path",
    "mode",
    "owner_session",
    "targets",
];
const TARGET_REQUIRED: [&str; 3] = ["kind", "target_id", "state"];

/// One non-blank line of the store, as `share_links._rows` reads it.
pub(crate) struct Row {
    /// The line without its newline.
    pub(crate) raw: String,
    /// The record when the line is a well-formed one.
    pub(crate) rec: Option<PyValue>,
    /// Its `artifact_id` when that is a string.
    pub(crate) aid: Option<String>,
    /// Why the line is malformed (`not JSON` or the validation text).
    pub(crate) err: Option<String>,
}

/// The link record store of one checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStore {
    pub(crate) data_dir: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) default_owner: String,
}

fn is_one_of(v: Option<&PyValue>, names: &[&str]) -> bool {
    matches!(v, Some(PyValue::Str(s)) if names.contains(&s.as_str()))
}

/// `share_links.validate`: `Err` carries the `LinkError` text.
pub(crate) fn validate(rec: &PyValue) -> Result<(), String> {
    let PyValue::Dict(pairs) = rec else {
        return Err("link record is not an object".into());
    };
    let has = |k: &str| pairs.iter().any(|(x, _)| x == k);
    let missing: Vec<&str> = REQUIRED.iter().copied().filter(|k| !has(k)).collect();
    if !missing.is_empty() {
        return Err(format!("link record lacks {}", missing.join(", ")));
    }
    let aid = match get(rec, "artifact_id") {
        Some(PyValue::Str(s)) if !s.is_empty() => s,
        _ => return Err("link record has an empty artifact_id".into()),
    };
    let mode = get(rec, "mode");
    if !is_one_of(mode, &MODES) {
        let shown = mode.map(repr).unwrap_or_default();
        return Err(format!(
            "link {aid}: mode {shown} is not one of ('linked', 'oneoff')"
        ));
    }
    let targets = match get(rec, "targets") {
        Some(PyValue::List(t)) if !t.is_empty() => t,
        _ => return Err(format!("link {aid}: targets must be a non-empty list")),
    };
    for t in targets {
        let PyValue::Dict(tp) = t else {
            return Err(format!(
                "link {aid}: a target lacks kind, target_id or state"
            ));
        };
        if TARGET_REQUIRED
            .iter()
            .any(|k| !tp.iter().any(|(x, _)| x == k))
        {
            return Err(format!(
                "link {aid}: a target lacks kind, target_id or state"
            ));
        }
        if !is_one_of(get(t, "kind"), &KINDS) || !is_one_of(get(t, "state"), &STATES) {
            return Err(format!("link {aid}: bad target kind or state"));
        }
        if get(t, "seen_comment_ids").is_some_and(|v| !matches!(v, PyValue::List(_))) {
            return Err(format!("link {aid}: seen_comment_ids must be a list"));
        }
    }
    Ok(())
}

/// `share_links.new_target`: every tracked field present, state `unverified`,
/// then `extra` applied as `dict.update`.
pub(crate) fn target_value(
    kind: &str,
    target_id: PyValue,
    permalink: PyValue,
    extra: Vec<(String, PyValue)>,
) -> PyValue {
    let s = |v: &str| PyValue::Str(v.to_owned());
    let mut t = PyValue::Dict(vec![
        ("kind".into(), s(kind)),
        ("target_id".into(), target_id),
        ("permalink".into(), permalink),
        ("access".into(), PyValue::List(Vec::new())),
        ("base_hash".into(), PyValue::Null),
        ("master_hash".into(), PyValue::Null),
        ("last_pushed_hash".into(), PyValue::Null),
        ("last_pushed_at".into(), PyValue::Null),
        ("last_target_edit".into(), PyValue::Null),
        ("last_polled_at".into(), PyValue::Null),
        ("state".into(), s("unverified")),
        ("last_error".into(), PyValue::Null),
        ("seen_comment_ids".into(), PyValue::List(Vec::new())),
        ("baseline_at".into(), PyValue::Null),
        ("push_pending".into(), PyValue::Null),
    ]);
    for (k, v) in extra {
        dict_set(&mut t, &k, v);
    }
    t
}

/// `share_links.new_target(kind, target_id, permalink)`.
pub fn new_target(kind: &str, target_id: &str, permalink: &str) -> ShareJson {
    let s = |v: &str| PyValue::Str(v.to_owned());
    ShareJson(target_value(kind, s(target_id), s(permalink), Vec::new()))
}

/// `share_links.content_hash`: sha256 of the [`super::normalise`] form, so
/// formatting-only round-trip noise is no edit.
pub fn content_hash(text: &str) -> String {
    let norms: Vec<String> = super::normalise::blocks(text)
        .into_iter()
        .map(|b| b.norm)
        .collect();
    sha256_hex(norms.join("\n").as_bytes())
}

fn line_of(rec: &PyValue) -> String {
    dumps(&sort_keys(rec), None, true)
}

impl LinkStore {
    /// A store over `data_dir`; `root` is the checkout relative masters resolve against.
    pub fn new(data_dir: PathBuf, root: PathBuf, default_owner: String) -> Self {
        Self {
            data_dir,
            root,
            default_owner,
        }
    }

    /// The script's defaults: `DOC_SYNC_DIR` else `<root>/local/doc-sync`, and
    /// `ARCHITECT_SESSION` else `tm-architect` as the imported records' owner.
    pub fn from_env(root: &Path, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let set = |k: &str| env(k).filter(|v| !v.is_empty());
        let data_dir =
            set("DOC_SYNC_DIR").map_or_else(|| root.join("local").join("doc-sync"), PathBuf::from);
        let owner = set("ARCHITECT_SESSION").unwrap_or_else(|| "tm-architect".into());
        Self::new(data_dir, root.to_path_buf(), owner)
    }

    /// `share_links.links_path()`.
    pub fn links_path(&self) -> PathBuf {
        self.data_dir.join("share-links.jsonl")
    }

    /// `_rows()`: every non-blank line in file order.
    pub(crate) fn rows(&self) -> Result<Vec<Row>, ShareError> {
        let Some(text) = read_text(&self.links_path())? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for ln in text.split_inclusive('\n') {
            if strip(ln).is_empty() {
                continue;
            }
            let raw = ln.trim_end_matches('\n').to_owned();
            let row = match loads(&raw) {
                Err(_) => Row {
                    raw,
                    rec: None,
                    aid: None,
                    err: Some("not JSON".into()),
                },
                Ok(v) => {
                    let aid = match get(&v, "artifact_id") {
                        Some(PyValue::Str(s)) => Some(s.clone()),
                        _ => None,
                    };
                    match validate(&v) {
                        Ok(()) => Row {
                            raw,
                            rec: Some(v),
                            aid,
                            err: None,
                        },
                        Err(e) => Row {
                            raw,
                            rec: None,
                            aid,
                            err: Some(e),
                        },
                    }
                }
            };
            out.push(row);
        }
        Ok(out)
    }

    /// `load_links()`: every well-formed record (malformed lines skipped).
    ///
    /// # Errors
    /// [`ShareError::Os`] / [`ShareError::Value`] when the store cannot be read.
    pub fn load_links(&self) -> Result<Vec<ShareJson>, ShareError> {
        Ok(self
            .rows()?
            .into_iter()
            .filter_map(|r| r.rec.map(ShareJson))
            .collect())
    }

    /// `get(artifact_id)`: the record; [`ShareError::Link`] when absent or malformed.
    ///
    /// # Errors
    /// [`ShareError::Link`], or a read failure.
    pub fn get(&self, artifact_id: &str) -> Result<ShareJson, ShareError> {
        for row in self.rows()? {
            if row.aid.as_deref() == Some(artifact_id) {
                if let Some(err) = row.err {
                    return Err(malformed(artifact_id, &err));
                }
                if let Some(rec) = row.rec {
                    return Ok(ShareJson(rec));
                }
            }
        }
        Err(ShareError::Link(format!(
            "no link record for {}",
            py_repr(artifact_id)
        )))
    }

    fn write_lines(&self, lines: &[String]) -> Result<(), ShareError> {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        replace_file(&self.links_path(), &text)
    }

    fn lock(&self) -> Result<crate::ledger::store::FlockGuard, ShareError> {
        lock(&self.data_dir.join("share-links.lock"))
    }

    /// `upsert(rec)`: insert or replace one record by `artifact_id`; other
    /// lines (malformed ones too) stay byte-identical, later duplicates drop.
    ///
    /// # Errors
    /// [`ShareError::Link`] for an invalid record; a read, lock or write failure.
    pub fn upsert(&self, rec: &ShareJson) -> Result<ShareJson, ShareError> {
        validate(&rec.0).map_err(ShareError::Link)?;
        let aid = rec.get_str("artifact_id").unwrap_or_default().to_owned();
        let line = line_of(&rec.0);
        let _guard = self.lock()?;
        let mut out = Vec::new();
        let mut done = false;
        for row in self.rows()? {
            if row.aid.as_deref() == Some(aid.as_str()) {
                if !done {
                    out.push(line.clone());
                    done = true;
                }
            } else {
                out.push(row.raw);
            }
        }
        if !done {
            out.push(line);
        }
        self.write_lines(&out)?;
        Ok(rec.clone())
    }

    /// `update_target(artifact_id, kind, target_id, **fields)`: sets `fields`
    /// (a JSON object) on every matching target under the lock; a malformed
    /// or absent record, or a result that no longer validates, writes nothing.
    ///
    /// # Errors
    /// [`ShareError::Link`]; [`ShareError::Value`] when `fields` is not an object.
    pub fn update_target(
        &self,
        artifact_id: &str,
        kind: &str,
        target_id: &str,
        fields: &ShareJson,
    ) -> Result<ShareJson, ShareError> {
        let PyValue::Dict(fields) = &fields.0 else {
            return Err(ShareError::Value(
                "update_target fields must be an object".into(),
            ));
        };
        let _guard = self.lock()?;
        let mut out = Vec::new();
        let mut hit = None;
        for row in self.rows()? {
            if row.aid.as_deref() != Some(artifact_id) {
                out.push(row.raw);
                continue;
            }
            if let Some(err) = row.err {
                return Err(malformed(artifact_id, &err));
            }
            let Some(mut rec) = row.rec else { continue };
            let mut matched = false;
            if let PyValue::Dict(pairs) = &mut rec
                && let Some((_, PyValue::List(targets))) =
                    pairs.iter_mut().find(|(k, _)| k == "targets")
            {
                for t in targets.iter_mut() {
                    let same = matches!(get(t, "kind"), Some(PyValue::Str(k)) if k == kind)
                        && matches!(get(t, "target_id"), Some(PyValue::Str(x)) if x == target_id);
                    if same {
                        for (k, v) in fields {
                            dict_set(t, k, v.clone());
                        }
                        matched = true;
                    }
                }
            }
            if matched {
                hit = Some(rec.clone());
            }
            validate(&rec).map_err(ShareError::Link)?;
            out.push(line_of(&rec));
        }
        let Some(hit) = hit else {
            return Err(ShareError::Link(format!(
                "no {kind} target {} on {}",
                py_repr(target_id),
                py_repr(artifact_id)
            )));
        };
        self.write_lines(&out)?;
        Ok(ShareJson(hit))
    }

    /// `set_master_commit(artifact_id, commit)`: `commit` is any JSON value.
    ///
    /// # Errors
    /// As [`Self::get`] and [`Self::upsert`].
    pub fn set_master_commit(
        &self,
        artifact_id: &str,
        commit: &ShareJson,
    ) -> Result<ShareJson, ShareError> {
        let mut rec = self.get(artifact_id)?;
        dict_set(&mut rec.0, "master_commit", commit.0.clone());
        self.upsert(&rec)
    }
}

/// `link record for <id!r> is malformed: <err>`.
pub(crate) fn malformed(artifact_id: &str, err: &str) -> ShareError {
    ShareError::Link(format!(
        "link record for {} is malformed: {err}",
        py_repr(artifact_id)
    ))
}
