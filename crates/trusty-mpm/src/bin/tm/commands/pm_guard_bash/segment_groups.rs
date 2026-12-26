//! The segments of a command, and the subshells each one stands in (#14108).
//!
//! Why: a `cd` in `( … )` ends with it. A rule that follows a `cd` needs to
//! know where a subshell starts and ends, or it judges what follows from the
//! wrong directory.
//! What: [`segments`] lists what `split_shell_segments` returns, each with the
//! subshells left and entered since the one before; none but under
//! [`super::body_reading::Reading::Groups`]. [`Directories`] keeps the
//! directory each one started in.
//! Test: `a_cd_in_round_brackets_ends_with_them_14108`,
//! `a_delete_in_round_brackets_follows_its_cd_14108`,
//! `each_segment_knows_the_subshells_around_it_14108`.

use std::path::PathBuf;

use super::{MAX_WRAPPER_DEPTH, brace_bodies, shell_lex, split_shell_segments_raw};

/// One command to judge.
pub(super) struct Segment {
    pub(super) text: String,
    /// The subshells that ended since the segment before, then the ones that
    /// started; one that did both is in neither.
    left: usize,
    entered: usize,
}

/// The segments of `command`, a wrapper's inner ones after it.
pub(super) fn segments(command: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    expand(command, 0, &mut out, &mut 0);
    out
}

/// Emit each of `command`'s segments, followed by the segments of whatever a
/// leading command wrapper would run (#6660).
///
/// Why: `sh -c "git worktree remove …"` reached every rule as a segment whose
/// program is `sh`, and no rule has an opinion about `sh`. Emitting the inner
/// command as ADDITIONAL segments is additive by construction: every segment
/// the caller saw before is still present, byte-identical and in the same
/// order, so no existing classification changes and the wrapped command is now
/// classified too.
///
/// The `cd`-tracking rules read these segments in order, so a `cd` inside a
/// wrapped string leaks into the segments that follow the wrapper, though the
/// wrapper's `cd` ends with it. That is the over-blocking direction this guard
/// prefers.
/// What: recurses through [`shell_lex::wrapped_command`] up to
/// [`MAX_WRAPPER_DEPTH`] layers. An [`shell_lex::WrappedCommand::Unlexable`]
/// wrapper contributes no inner segments; `classify_bash_segment` denies it
/// instead. #14108: `ended` counts the subshells that ended behind the last
/// segment. The segments come in the order of their starts, so one pass over
/// the subshells places them all.
/// Test: `wrappers_do_not_hide_the_inner_command_from_the_git_verb_rules`,
/// `each_segment_knows_the_subshells_around_it_14108`.
fn expand(command: &str, depth: usize, out: &mut Vec<Segment>, ended: &mut usize) {
    // #14108: each body's commands are additional segments, as a wrapper's are.
    let raws = brace_bodies::with_bodies(command, split_shell_segments_raw(command));
    let mut subshells = brace_bodies::subshells(command).into_iter().peekable();
    // Where each open subshell ends.
    let mut open: Vec<usize> = Vec::new();
    for raw in raws {
        let start = raw.as_ptr() as usize - command.as_ptr() as usize;
        let (mut left, mut entered) = (std::mem::take(ended), 0);
        loop {
            let next = subshells.next_if(|(from, _)| *from < start);
            let until = next.map_or(start, |(from, _)| from);
            while open.pop_if(|end| *end <= until).is_some() {
                if entered > 0 {
                    entered -= 1;
                } else {
                    left += 1;
                }
            }
            let Some((_, end)) = next else {
                break;
            };
            open.push(end);
            entered += 1;
        }
        out.push(Segment {
            text: raw.to_string(),
            left,
            entered,
        });
        if depth >= MAX_WRAPPER_DEPTH {
            continue;
        }
        if let shell_lex::WrappedCommand::Inner(inner) = shell_lex::wrapped_command(raw.trim()) {
            expand(&inner, depth + 1, out, ended);
        }
    }
    *ended += open.len();
}

/// The directory each open subshell was started in.
#[derive(Default)]
pub(super) struct Directories(Vec<PathBuf>);

impl Directories {
    /// Move `cwd` to where `segment` runs: back out of the subshells that
    /// ended, and unchanged into the ones that started.
    pub(super) fn place(&mut self, segment: &Segment, cwd: &mut PathBuf) {
        for _ in 0..segment.left {
            if let Some(outer) = self.0.pop() {
                *cwd = outer;
            }
        }
        for _ in 0..segment.entered {
            self.0.push(cwd.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::body_reading::{Reading, read_as};
    use super::*;

    /// How many subshells each segment of `command` named a letter stands in.
    fn depths(command: &str) -> Vec<(String, usize)> {
        let mut depth = 0;
        let mut found = Vec::new();
        for segment in read_as(Reading::Groups, || segments(command)) {
            depth = depth - segment.left + segment.entered;
            let text = segment.text.trim();
            if text.len() == 1 && text.chars().all(char::is_alphabetic) {
                found.push((text.to_owned(), depth));
            }
        }
        found
    }

    #[test]
    fn each_segment_knows_the_subshells_around_it_14108() {
        for (command, want) in [
            ("a; (b; c); d", "a0 b1 c1 d0"),
            ("(a; (b); c); d", "a1 b2 c1 d0"),
            ("(a);(b); c", "a1 b1 c0"),
            ("(a; ); b", "a1 b0"),
            ("bash -c '(a; )'; b", "a1 b0"),
            ("(bash -c 'a; (b)'; c); d", "a1 b2 c1 d0"),
            ("(a; b", "a0 b0"),
        ] {
            let found: Vec<String> = depths(command)
                .iter()
                .map(|(name, depth)| format!("{name}{depth}"))
                .collect();
            assert_eq!(found.join(" "), want, "{command}");
        }
    }
}
