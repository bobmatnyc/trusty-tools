//! The MCP server's allowed roots.
//!
//! Why (#13950): an MCP client is a model; the server must read only the
//! directories its operator named, never wherever a path argument points.
//! What: [`Roots::new`] canonicalizes each root once at start (a root that
//! does not exist is an error). [`Roots::resolve`] joins a relative path to
//! the first root, canonicalizes it (resolving `..` and every symlink), and
//! accepts it only when the real path lies inside a root, component by
//! component, and is a regular file. So `../x`, an absolute path elsewhere,
//! and a symlink inside a root that points outside it are all refused.
//! Test: `inside_paths_resolve`, `outside_paths_are_refused`,
//! `symlink_escape_is_refused`, `sibling_prefix_is_not_inside`

use std::path::{Path, PathBuf};

/// Canonical root directories.
#[derive(Debug, Clone)]
pub struct Roots {
    roots: Vec<PathBuf>,
}

/// Why a path was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The path does not exist or cannot be resolved.
    NotFound(String),
    /// The real path is outside every root.
    OutsideRoots(String),
    /// The real path is not a regular file.
    NotAFile(String),
}

impl Refusal {
    /// A short code: `not_found`, `outside_root` or `not_a_file`.
    pub fn kind(&self) -> &'static str {
        match self {
            Refusal::NotFound(_) => "not_found",
            Refusal::OutsideRoots(_) => "outside_root",
            Refusal::NotAFile(_) => "not_a_file",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NotFound(m) | Refusal::OutsideRoots(m) | Refusal::NotAFile(m) => {
                f.write_str(m)
            }
        }
    }
}

impl Roots {
    /// Canonicalizes `dirs`. Errors when `dirs` is empty, or a root is
    /// missing or not a directory.
    pub fn new(dirs: &[PathBuf]) -> Result<Roots, String> {
        if dirs.is_empty() {
            return Err("at least one allowed root is required".into());
        }
        let mut roots = Vec::with_capacity(dirs.len());
        for dir in dirs {
            let real = dir
                .canonicalize()
                .map_err(|e| format!("allowed root {}: {e}", dir.display()))?;
            if !real.is_dir() {
                return Err(format!("allowed root {} is not a directory", dir.display()));
            }
            roots.push(real);
        }
        Ok(Roots { roots })
    }

    /// The canonical roots, in the order given.
    pub fn dirs(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The real path of `requested` when it is a regular file inside a root.
    pub fn resolve(&self, requested: &str) -> Result<PathBuf, Refusal> {
        let path = Path::new(requested);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.roots[0].join(path)
        };
        let real = joined
            .canonicalize()
            .map_err(|e| Refusal::NotFound(format!("{requested}: {e}")))?;
        if !self.roots.iter().any(|root| real.starts_with(root)) {
            return Err(Refusal::OutsideRoots(format!(
                "{requested} resolves outside the allowed roots"
            )));
        }
        if !real.is_file() {
            return Err(Refusal::NotAFile(format!(
                "{requested} is not a regular file"
            )));
        }
        Ok(real)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> (tempfile::TempDir, Roots) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), "a").unwrap();
        std::fs::write(dir.path().join("secret.txt"), "s").unwrap();
        let roots = Roots::new(&[root]).unwrap();
        (dir, roots)
    }

    #[test]
    fn inside_paths_resolve() {
        let (_dir, roots) = tree();
        let rel = roots.resolve("sub/a.txt").unwrap();
        assert!(rel.ends_with("sub/a.txt"));
        let abs = roots.dirs()[0].join("sub/../sub/a.txt");
        assert_eq!(roots.resolve(abs.to_str().unwrap()).unwrap(), rel);
    }

    #[test]
    fn outside_paths_are_refused() {
        let (dir, roots) = tree();
        assert_eq!(
            roots.resolve("../secret.txt").unwrap_err().kind(),
            "outside_root"
        );
        let abs = dir.path().join("secret.txt");
        assert_eq!(
            roots.resolve(abs.to_str().unwrap()).unwrap_err().kind(),
            "outside_root"
        );
        assert_eq!(roots.resolve("sub").unwrap_err().kind(), "not_a_file");
        assert_eq!(roots.resolve("nope.txt").unwrap_err().kind(), "not_found");
        assert_eq!(
            roots
                .resolve("https://example.com/a.pdf")
                .unwrap_err()
                .kind(),
            "not_found"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_refused() {
        let (dir, roots) = tree();
        let root = roots.dirs()[0].clone();
        std::os::unix::fs::symlink(dir.path().join("secret.txt"), root.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
        assert_eq!(
            roots.resolve("link.txt").unwrap_err().kind(),
            "outside_root"
        );
        assert_eq!(
            roots.resolve("up/secret.txt").unwrap_err().kind(),
            "outside_root"
        );
    }

    #[test]
    fn sibling_prefix_is_not_inside() {
        let (dir, roots) = tree();
        let sibling = dir.path().join("rootx");
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(sibling.join("b.txt"), "b").unwrap();
        let p = sibling.join("b.txt");
        assert_eq!(
            roots.resolve(p.to_str().unwrap()).unwrap_err().kind(),
            "outside_root"
        );
    }

    #[test]
    fn missing_root_is_an_error() {
        assert!(Roots::new(&[]).is_err());
        assert!(Roots::new(&[PathBuf::from("/definitely/not/here")]).is_err());
    }
}
