//! The `os.path` and text helpers the lifecycle script leans on (#12287).
//!
//! Why: plan details and ledger rows print paths exactly as `os.path` builds
//! them, so the port composes them the same way.
//! What: posix `join`, `dirname`, `basename`, a non-strict `realpath`,
//! `_inside`, `lexists`/`exists`/`isdir`, the UTC stamp the script writes,
//! and `_last`, the script's "last stderr line, else `rc N`" idiom.
//! Test: `inside_is_a_path_boundary`, `realpath_resolves_the_existing_prefix`.

use std::path::Path;

/// `os.path.join(a, b)`.
pub(crate) fn join(a: &str, b: &str) -> String {
    if b.starts_with('/') || a.is_empty() {
        b.to_owned()
    } else if a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// `os.path.join(a, *parts)`.
pub(crate) fn join_all(a: &str, parts: &[&str]) -> String {
    parts.iter().fold(a.to_owned(), |acc, p| join(&acc, p))
}

/// `os.path.dirname(p)`.
pub(crate) fn dirname(p: &str) -> String {
    let head = match p.rfind('/') {
        Some(i) => &p[..=i],
        None => "",
    };
    let trimmed = head.trim_end_matches('/');
    if trimmed.is_empty() {
        head.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// `os.path.basename(p)`.
pub(crate) fn basename(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// `os.path.lexists(p)`.
pub(crate) fn lexists(p: &str) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// `os.path.exists(p)`.
pub(crate) fn exists(p: &str) -> bool {
    std::fs::metadata(p).is_ok()
}

/// `os.path.isdir(p)`.
pub(crate) fn isdir(p: &str) -> bool {
    Path::new(p).is_dir()
}

/// `os.path.realpath(p)` (non-strict): the longest existing prefix is
/// resolved, the rest is normalised lexically.
pub(crate) fn realpath(p: &str) -> String {
    let abs = if p.starts_with('/') {
        p.to_owned()
    } else {
        let cwd = std::env::current_dir()
            .map(|d| d.to_string_lossy().into_owned())
            .unwrap_or_default();
        join(&cwd, p)
    };
    let mut out = String::from("/");
    let mut resolving = true;
    for comp in abs.split('/') {
        match comp {
            "" | "." => continue,
            ".." => {
                out = dirname(&out);
                continue;
            }
            _ => {}
        }
        let next = join(&out, comp);
        if resolving {
            match std::fs::canonicalize(&next) {
                Ok(r) => {
                    out = r.to_string_lossy().into_owned();
                    continue;
                }
                Err(_) => resolving = false,
            }
        }
        out = next;
    }
    out
}

/// `_inside(root, p)`: `p` is `root` or below it, both resolved.
pub(crate) fn inside(root: &str, p: &str) -> bool {
    let (root, p) = (realpath(root), realpath(p));
    p == root || p.starts_with(&format!("{}/", root.trim_end_matches('/')))
}

/// `time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now))`.
pub(crate) fn utc_stamp(now: f64) -> String {
    // gmtime truncates toward zero; the clock is never before 1970 here.
    let secs = now.trunc() as i64;
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// `(err.strip().splitlines() or ["rc %d" % rc])[-1]`.
pub(crate) fn last_line(err: &str, rc: i32) -> String {
    crate::pystr::splitlines(crate::pystr::strip(err))
        .last()
        .map_or_else(|| format!("rc {rc}"), |l| (*l).to_owned())
}

/// `s[:n]` in code points.
pub(crate) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_is_a_path_boundary() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("proj");
        std::fs::create_dir(&root).unwrap();
        let r = root.to_string_lossy();
        assert!(inside(&r, &format!("{r}/src")));
        assert!(inside(&r, &r));
        assert!(!inside(&r, &format!("{r}-sibling")));
    }

    #[test]
    fn realpath_resolves_the_existing_prefix() {
        let t = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(t.path()).unwrap();
        let p = format!("{}/a/../b/./c", t.path().to_string_lossy());
        assert_eq!(realpath(&p), format!("{}/b/c", real.to_string_lossy()));
        assert_eq!(dirname("/a/b/"), "/a/b");
        assert_eq!(dirname("/a"), "/");
        assert_eq!(join("/a", "/b"), "/b");
        assert_eq!(last_line("  \n", 3), "rc 3");
        assert_eq!(last_line("x\nlast\n", 1), "last");
        assert_eq!(utc_stamp(1_800_000_000.0), "2027-01-15T08:00:00Z");
    }
}
