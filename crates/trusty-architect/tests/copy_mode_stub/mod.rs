//! #14264: runs a recorded fake tmux under the port's copy-mode prefix.
//!
//! Why: the goldens embed the fake tmux they were recorded with, and it knows
//! only the frozen scripts' `send-keys -t T …`. The port's real call is
//! `copy-mode -q -t T ; send-keys -t T …`.
//! What: [`under_copy_mode`] makes the fake drop that prefix from its argv
//! before it logs or answers, so argv still compares with the golden. A
//! `send-keys` with no prefix exits 9, so a port that loses it fails.
//! Test: `probe_matches_python_goldens`.

/// `fake` (a `#!/bin/sh` script) with the prefix check in front of its body.
pub fn under_copy_mode(fake: &str) -> String {
    let body = fake.strip_prefix("#!/bin/sh\n").unwrap_or(fake);
    format!(
        "#!/bin/sh\nleft=; skip=\nfor a; do\n  shift\n  \
         [ \"$a\" = copy-mode ] && skip=1 left=1\n  \
         [ -n \"$skip\" ] || set -- \"$@\" \"$a\"\n  \
         [ \"$a\" = ';' ] && skip=\n  \
         [ \"$a\" = send-keys ] && [ -z \"$left\" ] && exit 9\ndone\n{body}"
    )
}
