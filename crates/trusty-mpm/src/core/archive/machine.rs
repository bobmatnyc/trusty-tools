//! A stable per-machine id for the archive's object keys (#12739, M3).
//!
//! Why: the key's host segment came from the short host name alone, and two
//! machines can share one (`MacBook-Pro`), which would let one machine's
//! uploads overwrite the other's. A random id minted once per machine and kept
//! in the archive state directory tells them apart without any OS call.
//! What: [`machine_id`] reads `<state_dir>/machine-id`, or mints and writes a
//! 12-hex-digit id when asked to create one.
//! Test: `machine_id_is_stable_and_differs_between_machines` (`run_tests.rs`).

use std::path::Path;

/// File name of the id inside the archive state directory.
pub const MACHINE_ID_FILE: &str = "machine-id";

/// Length of a minted id, in hex digits.
const ID_LEN: usize = 12;

/// The machine id stored under `state_dir`, minting one when `create` is set.
///
/// What: a stored id is used when it is 8 to 64 ASCII hex digits; anything
/// else is replaced (with `create`) or ignored (without). Without `create`,
/// a missing or invalid id answers `Ok(None)` and nothing is written — the
/// dry-run path.
///
/// # Errors
/// An IO error creating the directory or writing the id.
pub fn machine_id(state_dir: &Path, create: bool) -> std::io::Result<Option<String>> {
    let path = state_dir.join(MACHINE_ID_FILE);
    if let Ok(text) = std::fs::read_to_string(&path) {
        let id = text.trim();
        if (8..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(Some(id.to_ascii_lowercase()));
        }
    }
    if !create {
        return Ok(None);
    }
    let minted: String = uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(ID_LEN)
        .collect();
    std::fs::create_dir_all(state_dir)?;
    let tmp = state_dir.join(format!("{MACHINE_ID_FILE}.tmp"));
    std::fs::write(&tmp, format!("{minted}\n"))?;
    std::fs::rename(&tmp, &path)?;
    Ok(Some(minted))
}
