//! The rig table's `boards` key: the GitHub Project boards `board_feed` polls.
//!
//! Why: `board_feed.py` hard-codes its `BOARDS` table (board numbers, owner
//! accounts, gh config directories, session names) for one installation.
//! The port reads the same table from `local/rig.json`, so the repository
//! holds no rig value (#12277).
//! What: [`parse_boards`] reads a list of objects with the script's keys:
//! `key`, `owner`, `number`, `gh_config` (a directory name under
//! `~/.config`), `url` and `sessions` (required), `kind` (`user` or
//! `organization`, default `organization`) and `min_interval_s` (default
//! `0`). An unknown key or a wrong type is a [`ConfigError`] that names the
//! entry and the key, never the value.
//! Test: `rig_reads_boards`, `rig_refuses_a_bad_board`.
// #12299: W4b slice 5, board_feed.py's BOARDS.

use super::{ConfigError, fail};
use crate::pyjson_load::{PyInt, PyValue};

/// One board of the rig table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RigBoard {
    /// `owner/number`, the board's label and state key.
    pub key: String,
    /// The GitHub login that owns the board.
    pub owner: String,
    /// `user` or `organization` (the GraphQL owner field).
    pub kind: String,
    /// The project number.
    pub number: i64,
    /// The gh config directory name under `~/.config`.
    pub gh_config: String,
    /// The board's web URL.
    pub url: String,
    /// The tmux session names whose dashboard rows show the board.
    pub sessions: Vec<String>,
    /// A floor on the polling interval, in seconds.
    pub min_interval_s: i64,
}

const REQUIRED: [&str; 6] = ["key", "owner", "number", "gh_config", "url", "sessions"];

/// Why: see the module doc.
/// What: `boards` as [`RigBoard`]s, in file order.
/// Test: `rig_reads_boards`, `rig_refuses_a_bad_board`.
///
/// # Errors
/// [`ConfigError`] naming `boards[i].<key>` for a missing, unknown or
/// wrong-type key, or `boards` itself when it is not a list of objects.
pub(super) fn parse_boards(path: &str, value: &PyValue) -> Result<Vec<RigBoard>, ConfigError> {
    let PyValue::List(items) = value else {
        return Err(fail(path, "boards", "a list of objects"));
    };
    items
        .iter()
        .enumerate()
        .map(|(i, v)| board(path, i, v))
        .collect()
}

fn board(path: &str, i: usize, v: &PyValue) -> Result<RigBoard, ConfigError> {
    let PyValue::Dict(pairs) = v else {
        return Err(fail(path, &format!("boards[{i}]"), "an object"));
    };
    let name = |k: &str| format!("boards[{i}].{k}");
    let mut b = RigBoard {
        key: String::new(),
        owner: String::new(),
        kind: "organization".to_owned(),
        number: 0,
        gh_config: String::new(),
        url: String::new(),
        sessions: Vec::new(),
        min_interval_s: 0,
    };
    for (k, val) in pairs {
        match (k.as_str(), val) {
            ("key", PyValue::Str(s)) => b.key.clone_from(s),
            ("owner", PyValue::Str(s)) => b.owner.clone_from(s),
            ("kind", PyValue::Str(s)) => b.kind.clone_from(s),
            ("gh_config", PyValue::Str(s)) => b.gh_config.clone_from(s),
            ("url", PyValue::Str(s)) => b.url.clone_from(s),
            ("number", PyValue::Int(PyInt::Small(n))) => b.number = *n,
            ("min_interval_s", PyValue::Int(PyInt::Small(n))) => b.min_interval_s = *n,
            ("sessions", PyValue::List(l)) => {
                b.sessions = l
                    .iter()
                    .map(|s| match s {
                        PyValue::Str(s) => Ok(s.clone()),
                        _ => Err(fail(path, &name(k), "a list of strings")),
                    })
                    .collect::<Result<_, _>>()?;
            }
            ("key" | "owner" | "kind" | "gh_config" | "url", _) => {
                return Err(fail(path, &name(k), "a string"));
            }
            ("number" | "min_interval_s", _) => return Err(fail(path, &name(k), "an integer")),
            ("sessions", _) => return Err(fail(path, &name(k), "a list of strings")),
            _ => {
                return Err(ConfigError(format!(
                    "{path}: {}: is not a board key",
                    name(k)
                )));
            }
        }
    }
    if let Some(k) = REQUIRED
        .iter()
        .find(|k| !pairs.iter().any(|(x, _)| x == *k))
    {
        return Err(ConfigError(format!("{path}: {}: is required", name(k))));
    }
    Ok(b)
}
