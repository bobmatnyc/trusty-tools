//! The names the file store never records and never opens.
//!
//! Why: a store holds secrets and machine state next to the owner's files
//! (a `.git` directory, tokens, sockets, the register database). Hashing them
//! would open them, and recording them would put their names and digests in
//! the record.
//! What: [`is_excluded`] tests one path component against the design's list;
//! the scan checks each directory entry's name before it reads anything else
//! about the entry, and a directory with an excluded name is not descended.
//! Test: `super::tests::exclusion_matches_the_design_list`,
//! `super::tests::excluded_names_are_never_recorded_or_opened`.

/// The prefix of the writer's temporary file, so a scan that runs during a
/// write never records the half-written file.
pub(crate) const TEMP_PREFIX: &str = ".ta-write-";

/// Names excluded exactly.
const EXACT: &[&str] = &[
    ".git",
    ".venv",
    ".env.local",
    "tokens.json",
    "owner-token",
    "recovery.key",
    ".DS_Store",
];

/// Names excluded by prefix: the register database and its journal files,
/// AppleDouble files, Office and LibreOffice lock files, the writer's temp file.
const PREFIX: &[&str] = &["register.sqlite3", "._", "~$", ".~lock", TEMP_PREFIX];

/// Names excluded by suffix.
const SUFFIX: &[&str] = &[".sealed", ".sock"];

/// Whether one path component is excluded.
/// Test: `super::tests::exclusion_matches_the_design_list`.
pub fn is_excluded(name: &str) -> bool {
    EXACT.contains(&name)
        || PREFIX.iter().any(|p| name.starts_with(p))
        || SUFFIX.iter().any(|s| name.ends_with(s))
}

/// Whether any component of a store-relative `/`-separated path is excluded.
/// Test: `super::tests::the_writer_refuses_paths_outside_or_excluded`.
pub fn path_excluded(rel: &str) -> bool {
    rel.split('/').any(is_excluded)
}
