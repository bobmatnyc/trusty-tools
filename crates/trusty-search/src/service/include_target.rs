//! Where an include path that no longer resolves points (#13873).
//!
//! Why: an include path symlinked inside the root (`pkg -> vendor/pkg`) is
//! walked at its real path, so its stored keys sit under `vendor/pkg/`. When
//! the target can no longer be entered, `canonicalize` fails and the include
//! path is unread. Its text, `<root>/pkg`, prefixes none of those keys, so the
//! prune would drop them.
//! What: [`readable_target`] resolves each symlink it can still read and keeps
//! the rest of the path as text.
//! Test: `an_unresolved_symlinked_include_path_keeps_its_files`.

use std::path::{Component, Path, PathBuf};

/// Most symlinks followed; past it, the rest of the path is kept as text.
const MAX_LINKS: usize = 40;

/// `raw` with every symlink resolved that can still be read, then as text.
///
/// What: walks `raw` one component at a time. A symlink is replaced by its
/// target, read relative to the directory that holds it; `..` drops one
/// resolved component. From the first component that cannot be inspected,
/// the remainder is appended as text. Never fails: the worst case is `raw`
/// with `.` and `..` folded.
/// Test: `an_unresolved_symlinked_include_path_keeps_its_files`.
pub(crate) fn readable_target(raw: &Path) -> PathBuf {
    let mut pending = pieces(raw);
    let (mut real, mut readable, mut links) = (PathBuf::new(), true, 0usize);
    while let Some(piece) = pending.pop() {
        match piece.components().next() {
            Some(Component::Prefix(_)) => real = piece,
            Some(Component::RootDir) => real.push(&piece),
            Some(Component::ParentDir) => {
                real.pop();
            }
            Some(Component::Normal(_)) => {
                let next = real.join(&piece);
                if readable {
                    match link_target(&next) {
                        Ok(Some(target)) if links < MAX_LINKS => {
                            links += 1;
                            pending.extend(pieces(&target));
                            continue;
                        }
                        Ok(_) => {}
                        Err(_) => readable = false,
                    }
                }
                real = next;
            }
            Some(Component::CurDir) | None => {}
        }
    }
    real
}

/// The components of `path`, last first, so `pop` yields them in order.
fn pieces(path: &Path) -> Vec<PathBuf> {
    path.components()
        .rev()
        .map(|c| PathBuf::from(c.as_os_str()))
        .collect()
}

/// The target of `path` when it is a symlink, `None` when it is not.
fn link_target(path: &Path) -> std::io::Result<Option<PathBuf>> {
    if path.symlink_metadata()?.file_type().is_symlink() {
        return std::fs::read_link(path).map(Some);
    }
    Ok(None)
}
