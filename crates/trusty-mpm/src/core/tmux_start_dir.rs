//! The start directory of a tmux session, in the form tmux reads back unchanged.
//!
//! Why: tmux expands formats (`#{…}`, `#S`) in `new-session -c`, and takes a
//! `;` at the end of any argument as its command separator. A folder with such
//! a name would start the session in another folder than the one tm judged, or
//! in the home folder.
//! What: [`literal_start_dir`].
//! Test: `bare_shape_checked_start_directory_is_literal_for_tmux`.

/// `dir` with every `#` doubled and a last `;` escaped, as tmux reads them back.
///
/// Why: see the module doc.
/// What: a run of `#` right before `[` stays as it is, because tmux does not
/// expand `#[` in a start directory and keeps each `#` there. Only a `;` at the
/// very end gets a backslash; tmux removes that one and keeps any before it.
/// Test: `bare_shape_checked_start_directory_is_literal_for_tmux`.
pub(crate) fn literal_start_dir(dir: &str) -> String {
    let mut out = String::with_capacity(dir.len());
    let mut rest = dir;
    while let Some(at) = rest.find('#') {
        let (before, from) = rest.split_at(at);
        let after = from.trim_start_matches('#');
        let run = &from[..from.len() - after.len()];
        out.push_str(before);
        out.push_str(run);
        if !after.starts_with('[') {
            out.push_str(run);
        }
        rest = after;
    }
    out.push_str(rest);
    if out.ends_with(';') {
        out.insert(out.len() - 1, '\\');
    }
    out
}
