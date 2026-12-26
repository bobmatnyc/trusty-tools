//! The MCP server's allowed roots.
//!
//! Why (#13950): an MCP client is a model; the server must read only the
//! directories its operator named, never wherever a path argument points.
//! What: [`Roots::new`] canonicalizes each root once at start (a root that
//! does not exist is an error). [`Roots::open`] joins a relative path to
//! the first root and opens it, then proves the opened handle is inside a
//! root ([`Roots::check_handle`]): the kernel's path for that handle must
//! lie inside a root, component by component, and the handle must be a
//! regular file. The caller reads the bytes from that same handle, so a
//! path swapped after the check cannot change which file is read. `../x`,
//! an absolute path elsewhere, and a symlink pointing out of a root are all
//! refused. The open is non-blocking, so a FIFO cannot stall the server.
//! Test: `inside_paths_resolve`, `outside_paths_are_refused`,
//! `symlink_escape_is_refused`, `sibling_prefix_is_not_inside`,
//! `handle_opened_outside_is_refused_after_a_swap`,
//! `swap_after_open_does_not_change_the_bytes`

use std::fs::File;
use std::io;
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

    /// Opens `requested` (relative paths against the first root) and proves
    /// the handle is a regular file inside a root. Returns the handle's real
    /// path and the handle; read the bytes from this handle only.
    ///
    /// #13950 delta review: the path is canonicalized and checked against the
    /// roots first, so a path outside them is refused without being opened;
    /// the handle is checked again after the open.
    /// Test: `outside_path_is_refused_without_opening`
    pub fn open(&self, requested: &str) -> Result<(PathBuf, File), Refusal> {
        let path = Path::new(requested);
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.roots[0].join(path)
        };
        let named = joined
            .canonicalize()
            .map_err(|e| Refusal::NotFound(format!("{requested}: {e}")))?;
        if !self.roots.iter().any(|root| named.starts_with(root)) {
            return Err(Refusal::OutsideRoots(format!(
                "{requested} resolves outside the allowed roots"
            )));
        }
        let file =
            open_nonblocking(&named).map_err(|e| Refusal::NotFound(format!("{requested}: {e}")))?;
        let real = self.check_handle(&file).map_err(|r| match r {
            Refusal::OutsideRoots(_) => {
                Refusal::OutsideRoots(format!("{requested} resolves outside the allowed roots"))
            }
            Refusal::NotAFile(_) => Refusal::NotAFile(format!("{requested} is not a regular file")),
            other => other,
        })?;
        Ok((real, file))
    }

    /// Why (#13950 review): a path checked and then read by name can be
    /// swapped in between; the check must be on what was opened.
    /// What: the kernel's current path for `file` (`F_GETPATH` on macOS,
    /// `/proc/self/fd` on Linux) must lie inside a root, and `file` must be a
    /// regular file. Elsewhere it is refused: no platform-blind fallback.
    /// Test: `handle_opened_outside_is_refused_after_a_swap`
    pub fn check_handle(&self, file: &File) -> Result<PathBuf, Refusal> {
        let real = handle_path(file)
            .map_err(|e| Refusal::NotFound(format!("cannot name the opened file: {e}")))?;
        if !self.roots.iter().any(|root| real.starts_with(root)) {
            return Err(Refusal::OutsideRoots(format!(
                "{} is outside the allowed roots",
                real.display()
            )));
        }
        let meta = file
            .metadata()
            .map_err(|e| Refusal::NotFound(format!("{}: {e}", real.display())))?;
        if !meta.is_file() {
            return Err(Refusal::NotAFile(format!(
                "{} is not a regular file",
                real.display()
            )));
        }
        Ok(real)
    }
}

/// Opens read-only without blocking on a FIFO or device.
fn open_nonblocking(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

/// The kernel's path for an open file.
#[cfg(target_os = "macos")]
fn handle_path(file: &File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
    // SAFETY: F_GETPATH writes at most MAXPATHLEN (== PATH_MAX) bytes plus
    // a NUL into `buf`, which holds PATH_MAX + 1; the fd is owned by `file`.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
    if rc == -1 {
        return Err(io::Error::last_os_error());
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

/// The kernel's path for an open file.
#[cfg(target_os = "linux")]
fn handle_path(file: &File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// No handle-path API here; refuse rather than check a name.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn handle_path(_file: &File) -> io::Result<PathBuf> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the MCP server reads files only on macOS and Linux",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(roots: &Roots, requested: &str) -> Result<PathBuf, Refusal> {
        roots.open(requested).map(|(p, _)| p)
    }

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
        let rel = path(&roots, "sub/a.txt").unwrap();
        assert!(rel.ends_with("sub/a.txt"));
        let abs = roots.dirs()[0].join("sub/../sub/a.txt");
        assert_eq!(path(&roots, abs.to_str().unwrap()).unwrap(), rel);
    }

    #[test]
    fn outside_paths_are_refused() {
        let (dir, roots) = tree();
        assert_eq!(
            path(&roots, "../secret.txt").unwrap_err().kind(),
            "outside_root"
        );
        let abs = dir.path().join("secret.txt");
        assert_eq!(
            path(&roots, abs.to_str().unwrap()).unwrap_err().kind(),
            "outside_root"
        );
        assert_eq!(path(&roots, "sub").unwrap_err().kind(), "not_a_file");
        assert_eq!(path(&roots, "nope.txt").unwrap_err().kind(), "not_found");
        assert_eq!(
            path(&roots, "https://example.com/a.pdf")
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
        assert_eq!(path(&roots, "link.txt").unwrap_err().kind(), "outside_root");
        assert_eq!(
            path(&roots, "up/secret.txt").unwrap_err().kind(),
            "outside_root"
        );
    }

    // #13950 review: a handle opened while `link.txt` pointed outside stays
    // outside after the link is swapped to an inside file; checking the name
    // would have accepted it.
    #[cfg(unix)]
    #[test]
    fn handle_opened_outside_is_refused_after_a_swap() {
        let (dir, roots) = tree();
        let root = roots.dirs()[0].clone();
        let link = root.join("link.txt");
        std::os::unix::fs::symlink(dir.path().join("secret.txt"), &link).unwrap();
        let handle = File::open(&link).unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(root.join("sub/a.txt"), &link).unwrap();
        assert_eq!(
            roots.check_handle(&handle).unwrap_err().kind(),
            "outside_root"
        );
    }

    // The read comes from the checked handle: a swap after `open` does not
    // reach the bytes.
    #[cfg(unix)]
    #[test]
    fn swap_after_open_does_not_change_the_bytes() {
        use std::io::Read;
        let (dir, roots) = tree();
        let root = roots.dirs()[0].clone();
        let link = root.join("link.txt");
        std::os::unix::fs::symlink(root.join("sub/a.txt"), &link).unwrap();
        let (_, mut file) = roots.open("link.txt").unwrap();
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret.txt"), &link).unwrap();
        let mut bytes = String::new();
        file.read_to_string(&mut bytes).unwrap();
        assert_eq!(bytes, "a");
    }

    // #13950 delta review: an outside path is refused before any open. An
    // unreadable outside file would fail to open (`not_found`) if it were
    // opened; a FIFO outside is refused at once instead of being opened.
    #[cfg(unix)]
    #[test]
    fn outside_path_is_refused_without_opening() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, roots) = tree();
        let locked = dir.path().join("locked.txt");
        std::fs::write(&locked, "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let fifo = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        for outside in [&locked, &fifo] {
            let refusal = path(&roots, outside.to_str().unwrap()).unwrap_err();
            assert_eq!(
                refusal.kind(),
                "outside_root",
                "{}: {refusal}",
                outside.display()
            );
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn sibling_prefix_is_not_inside() {
        let (dir, roots) = tree();
        let sibling = dir.path().join("rootx");
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(sibling.join("b.txt"), "b").unwrap();
        let p = sibling.join("b.txt");
        assert_eq!(
            path(&roots, p.to_str().unwrap()).unwrap_err().kind(),
            "outside_root"
        );
    }

    #[test]
    fn missing_root_is_an_error() {
        assert!(Roots::new(&[]).is_err());
        assert!(Roots::new(&[PathBuf::from("/definitely/not/here")]).is_err());
    }
}
