//! Memory palaces: which map to a project, and the verified interim copy (#12287).
//!
//! Why: archive and decommission archive a project's memory recoverably,
//! and trusty-memory has no archive verb yet, so the lifecycle copies the
//! palace and proves the copy byte for byte; the palace stays in place.
//! What: `memory_targets` (the pinned palace, else palaces named
//! owner-repo, repo or the alias), `tree` (`_tree`: size and sha256 per
//! regular file), `archive_palace` (`_archive_palace`: copy, re-hash,
//! manifest) and `rmtree` (`shutil.rmtree` with the script's chmod-and-retry
//! `onerror`). Departure: an unreadable pin file or palaces directory is the
//! `memory-unreadable` refusal (see the README).
//! Test: `lifecycle_cases_match_the_goldens` (`pinned-palace`,
//! `palace-data-dir-mismatch`), `copy_tree_reports_every_failure`.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};

use super::model::{Refusal, refusal};
use super::ports::{Row, sha256_file};
use super::pyos::{isdir, join, join_all, lexists, utc_stamp};
use super::{Ctx, LifecycleError};
use crate::dashboard::canonical::python_pretty;
use crate::pystr::py_repr;

const MANIFEST: &str = "ARCHIVE-MANIFEST.json";

/// `_memory_targets(ctx, row)`: `(palace, how)` pairs, or the refusal.
pub(crate) fn memory_targets(ctx: &Ctx, row: &Row) -> Result<Vec<(String, String)>, Refusal> {
    let dirs = ctx
        .ports
        .palace_dirs()
        .map_err(|e| refusal("memory-unreadable", e))?;
    let mut have: BTreeMap<String, String> = BTreeMap::new();
    for n in dirs {
        have.insert(n.to_lowercase(), n);
    }
    let pinned = match row.path.as_deref() {
        Some(p) if !p.is_empty() && isdir(p) => ctx
            .ports
            .pinned_palace(p)
            .map_err(|e| refusal("memory-unreadable", e))?,
        _ => None,
    };
    if let Some(pin) = pinned.filter(|p| !p.is_empty()) {
        return Ok(have
            .get(&pin.to_lowercase())
            .map(|n| vec![(n.clone(), "pinned".to_owned())])
            .unwrap_or_default());
    }
    let owner_repo = row
        .owner
        .as_deref()
        .filter(|o| !o.is_empty())
        .map(|o| format!("{o}-{}", row.repo.as_deref().unwrap_or("None")));
    let mut out: Vec<(String, String)> = Vec::new();
    for (how, name) in [
        ("owner-repo", owner_repo),
        ("repo", row.repo.clone()),
        ("alias", Some(row.name.clone())),
    ] {
        if let Some(n) = have.get(&name.unwrap_or_default().to_lowercase())
            && !out.iter().any(|(x, _)| x == n)
        {
            out.push((n.clone(), how.to_owned()));
        }
    }
    Ok(out)
}

/// One file of a tree: `(bytes, sha256)`.
pub(crate) type Tree = BTreeMap<String, (u64, String)>;

fn walk(base: &str, rel: &str, files: &mut Vec<String>) {
    let dir = if rel.is_empty() {
        base.to_owned()
    } else {
        join(base, rel)
    };
    // os.walk skips a directory it cannot list.
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = if rel.is_empty() {
            name.clone()
        } else {
            join(rel, &name)
        };
        let full = join(base, &r);
        let is_dir = std::fs::metadata(&full).is_ok_and(|m| m.is_dir());
        let is_link = std::fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink());
        if is_dir {
            if !is_link {
                subdirs.push(r);
            }
        } else if name != MANIFEST && !is_link && std::path::Path::new(&full).is_file() {
            files.push(r);
        }
    }
    for s in subdirs {
        walk(base, &s, files);
    }
}

/// `_tree(d)`: every regular, non-link file but the manifest.
pub(crate) fn tree(d: &str) -> Result<Tree, LifecycleError> {
    let mut files = Vec::new();
    walk(d, "", &mut files);
    files.sort();
    let mut out = Tree::new();
    for rel in files {
        let full = join(d, &rel);
        let len = std::fs::metadata(&full)
            .map_err(|e| LifecycleError::os(&e, &full))?
            .len();
        out.insert(rel, (len, sha256_file(&full)?));
    }
    Ok(out)
}

fn copy_into(src: &str, dst: &str, errors: &mut Vec<String>) -> Result<(), LifecycleError> {
    if lexists(dst) {
        return Err(LifecycleError::new(
            "FileExistsError",
            format!("[Errno 17] File exists: {}", py_repr(dst)),
        ));
    }
    std::fs::create_dir_all(dst).map_err(|e| LifecycleError::os(&e, dst))?;
    let rd = std::fs::read_dir(src).map_err(|e| LifecycleError::os(&e, src))?;
    for e in rd {
        let e = e.map_err(|e| LifecycleError::os(&e, src))?;
        let name = e.file_name().to_string_lossy().into_owned();
        let (s, d) = (join(src, &name), join(dst, &name));
        if isdir(&s) {
            if let Err(err) = copy_into(&s, &d, errors) {
                errors.push(format!(
                    "({}, {}, {})",
                    py_repr(&s),
                    py_repr(&d),
                    py_repr(&err.msg)
                ));
            }
        } else if let Err(err) = std::fs::copy(&s, &d) {
            let text = crate::writers::errno_text(&err, &s);
            errors.push(format!(
                "({}, {}, {})",
                py_repr(&s),
                py_repr(&d),
                py_repr(&text)
            ));
        }
    }
    Ok(())
}

/// `shutil.copytree(src, dest, symlinks=False)`: links are followed; a file
/// that fails is recorded and the rest still copied, then `shutil.Error`.
pub(crate) fn copy_tree(src: &str, dst: &str) -> Result<(), LifecycleError> {
    let mut errors = Vec::new();
    copy_into(src, dst, &mut errors)?;
    if errors.is_empty() {
        Ok(())
    } else {
        Err(LifecycleError::new(
            "Error",
            format!("[{}]", errors.join(", ")),
        ))
    }
}

/// `_archive_palace(ctx, row, palace)`: the copy's record.
pub(crate) fn archive_palace(
    ctx: &Ctx,
    owner: &str,
    repo: &str,
    palace: &str,
) -> Result<Value, LifecycleError> {
    let p = &ctx.ports;
    let Some(src) = p.palace_data_dir(palace) else {
        return Ok(json!({"palace": palace, "status": "skipped",
                         "detail": format!("palace.json data_dir does not match {palace}")}));
    };
    let dest = join_all(&ctx.memory_root, &[owner, repo, palace]);
    let (ok, measure) = p.palace_compact_measure(palace);
    let before = tree(&src)?;
    copy_tree(&src, &dest)?;
    let after = tree(&dest)?;
    if before != after {
        let _ = std::fs::remove_dir_all(&dest);
        return Ok(json!({"palace": palace, "status": "failed",
            "detail": "copy did not verify (source changed during copy, or a file differs); copy removed, retry"}));
    }
    let files: serde_json::Map<String, Value> = after
        .iter()
        .map(|(rel, (bytes, sha))| (rel.clone(), json!({"bytes": bytes, "sha256": sha})))
        .collect();
    let vectors = p.palace_vectors(palace);
    let manifest = json!({
        "palace": palace, "source": src, "archived_at": utc_stamp(p.now()), "files": files,
        "vectors": vectors, "source_version": p.memory_version(),
        "compact": if ok { measure.clone() } else { format!("not measured: {measure}") },
        "status": "memory archive: pending native feature (interim copy; the palace was left in place)",
    });
    let path = join(&dest, MANIFEST);
    std::fs::write(&path, python_pretty(&manifest)).map_err(|e| LifecycleError::os(&e, &path))?;
    let shown = if measure.is_empty() {
        "n/a"
    } else {
        measure.as_str()
    };
    Ok(
        json!({"palace": palace, "status": "ok", "path": dest, "files": after.len(), "vectors": vectors,
        "detail": format!("{} files verified by sha256; memory archive: pending native feature (palace left in place; dream: no CLI verb, compact: {shown})", after.len())}),
    )
}

/// `_rm_ro`: make `path` writable, then try the removal once more.
fn retry(
    path: &str,
    f: fn(&str) -> std::io::Result<()>,
    first: std::io::Error,
) -> Result<(), LifecycleError> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o200))
        .map_err(|_| LifecycleError::os(&first, path))?;
    f(path).map_err(|e| LifecycleError::os(&e, path))
}

/// Why: `shutil.rmtree(root, onerror=_rm_ro)`; a root swapped for a link
/// between plan and delete must not delete the link target's contents.
/// What: a root that is a symlink is an `OSError` before any removal;
/// nested links are removed, never followed.
/// Test: `rmtree_refuses_a_symlinked_root`, `copy_tree_reports_every_failure`.
pub(crate) fn rmtree(root: &str) -> Result<(), LifecycleError> {
    // #12287: shutil.rmtree refuses a symlink root; never descend into one.
    let top = std::fs::symlink_metadata(root).map_err(|e| LifecycleError::os(&e, root))?;
    if top.file_type().is_symlink() {
        return Err(LifecycleError::new(
            "OSError",
            "Cannot call rmtree on a symbolic link",
        ));
    }
    let rd = std::fs::read_dir(root).map_err(|e| LifecycleError::os(&e, root))?;
    for e in rd {
        let e = e.map_err(|e| LifecycleError::os(&e, root))?;
        let p = join(root, &e.file_name().to_string_lossy());
        let meta = std::fs::symlink_metadata(&p).map_err(|e| LifecycleError::os(&e, &p))?;
        if meta.is_dir() {
            rmtree(&p)?;
        } else if let Err(err) = std::fs::remove_file(&p) {
            retry(&p, |x| std::fs::remove_file(x), err)?;
        }
    }
    if let Err(err) = std::fs::remove_dir(root) {
        retry(root, |x| std::fs::remove_dir(x), err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rmtree_refuses_a_symlinked_root() {
        let t = tempfile::tempdir().unwrap();
        let target = t.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("f"), "kept").unwrap();
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let res = rmtree(&link.to_string_lossy());
        // A failed removal may chmod the target; reopen it before looking inside.
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            target.join("f").exists(),
            "the link target's file was deleted"
        );
        assert_eq!(res.unwrap_err().kind, "OSError");
        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "the link was removed"
        );
    }

    #[test]
    fn copy_tree_reports_every_failure() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("s");
        std::fs::create_dir_all(src.join("d")).unwrap();
        std::fs::write(src.join("a"), "1").unwrap();
        std::fs::write(src.join("d/b"), "2").unwrap();
        std::os::unix::fs::symlink("/zz-missing-12287", src.join("dangling")).unwrap();
        let s = src.to_string_lossy().into_owned();
        let d = t.path().join("x/y").to_string_lossy().into_owned();
        let err = copy_tree(&s, &d).unwrap_err();
        assert_eq!(err.kind, "Error");
        assert!(err.msg.contains("dangling"), "{}", err.msg);
        let got = tree(&d).unwrap();
        assert_eq!(
            got.keys().cloned().collect::<Vec<_>>(),
            vec!["a".to_owned(), "d/b".to_owned()]
        );
        assert_eq!(copy_tree(&s, &d).unwrap_err().kind, "FileExistsError");
        rmtree(&d).unwrap();
        assert!(!lexists(&d));
    }
}
