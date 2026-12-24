//! Fold an append-only file once and read only what was added since (#11038).
//!
//! Stub for the red commit: it reads nothing.

use std::path::Path;

/// How many bytes before the read position a refresh compares.
pub const CHECK_BYTES: usize = 4096;

/// A state built line by line.
pub trait LineFold: Default + Clone {
    /// Add one line.
    fn line(&mut self, line: &str);
}

/// What one [`FoldedFile::refresh`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Refresh {
    /// Bytes read from the file.
    pub bytes_read: u64,
    /// The old state was dropped.
    pub rebuilt: bool,
}

/// One file and the state its lines fold to.
#[derive(Debug, Default)]
pub struct FoldedFile<F> {
    complete: F,
}

impl<F: LineFold> FoldedFile<F> {
    /// The folded state.
    pub fn view(&self) -> &F {
        &self.complete
    }

    /// Bring the state up to date with `path`.
    pub fn refresh(&mut self, _path: &Path) -> std::io::Result<Refresh> {
        Ok(Refresh::default())
    }
}

#[cfg(test)]
#[path = "folded_file_tests.rs"]
mod tests;
