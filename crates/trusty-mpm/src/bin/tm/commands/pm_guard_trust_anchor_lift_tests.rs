//! #12419: a quoted here-document body is blanked before the shared lifter and
//! tokenizer read quotes, so prose with an apostrophe inside `$(cat <<'EOF' …)`
//! or after a pipe no longer reads as an unclosed quote. The final verdict is
//! judged: the main-checkout write boundary (ADR-0044) runs first, then the
//! trust-anchor floor.

use super::tests::{Fixture, fixture, payload, pm_env};
use super::*;
use crate::commands::pm_guard_write_boundary::evaluate_main_checkout_write;
use serde_json::json;

/// The verdict the hook reaches for a PM `command` run from a main checkout:
/// the write boundary first, then the trust-anchor floor.
fn verdict(fx: &Fixture, command: &str) -> Option<String> {
    let input = json!({ "command": command });
    evaluate_main_checkout_write("Bash", Some(&input), &fx.cwd)
        .or_else(|| evaluate(&payload(fx, "Bash", input), &pm_env(fx), MpmConfig::default))
}

/// The fixture's working directory, made a main checkout (a `.git` directory).
fn main_checkout() -> Fixture {
    let fx = fixture();
    std::fs::create_dir_all(fx.cwd.join(".git")).expect("mkdir .git");
    fx
}

/// #12419: the logged class B and C shapes, sanitised.
#[test]
fn heredoc_prose_with_an_apostrophe_is_allowed_12419() {
    let fx = main_checkout();
    for command in [
        // B: a quoted heredoc inside `$( … )`.
        "B2=$(cat <<'EOF'\nThe owner's note: ship it (today).\nEOF\n) && gh issue comment 1 --body \"$B2\"",
        // C: the heredoc opens in an earlier pipe stage than the verb.
        "python3 tool.py f.txt <<'EOF' | sed -n 1,4p\nThe owner's rule stands.\nEOF",
        "cat <<'EOF' | tee notes.md\nIt's a note.\nEOF",
        "cat <<'EOF' | cp a.txt b.txt\nIt's a note.\nEOF",
        "cat <<'EOF' | sed -i '' s/a/b/ a.txt\nIt's a note.\nEOF",
        // C: a `\`-newline continuation after a `cd` lexed as an empty operand.
        "cd /tmp/wt && sed -i '' -E \\\n -e 's#a#b#' file.txt",
        "cd /tmp/wt && sed -i '' -E \\\n  -e 's#a#b#' \\\n  -e 's#c#d#' file.txt",
    ] {
        assert_eq!(verdict(&fx, command), None, "denied: {command}");
    }
}

/// #12419: blanking a body never hides a write to an anchor, and a body the
/// lifter cannot close is still refused.
#[test]
fn a_heredoc_beside_an_anchor_write_is_still_denied_12419() {
    let fx = main_checkout();
    for command in [
        "cat <<'EOF' | tee ~/.trusty-mpm/config.toml\nIt's a note.\nEOF", // path-literal: allow (guard input)
        "cat <<'EOF' | tee $HOME/.trusty-mpm/config.toml\nIt's a note.\nEOF", // path-literal: allow (guard input)
        "cat <<'EOF' | sed -i '' s/a/b/ ~/.trusty-mpm/config.toml\nIt's a note.\nEOF", // path-literal: allow (guard input)
        "python3 t.py <<'EOF' | cp a.txt ~/.ssh/authorized_keys\nIt's a note.\nEOF",
        // A body a shell runs is shell source, never blanked.
        "bash <<'EOF'\ncp a.txt ~/.trusty-mpm/config.toml\nEOF", // path-literal: allow (guard input)
        "B=$(cat <<'EOF'\nIt's a note.\nEOF\n) && cp a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "B=$(cat <<'EOF'\nIt's a note.\nEOF\necho x > ~/.trusty-mpm/config.toml)", // path-literal: allow (guard input)
        "sed -i '' -E \\\n -e 's#a#b#' ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        // #12419 fix round: a `\`-newline that fuses an anchor path.
        "echo x > ~/.trusty-\\\nmpm/config.toml",
    ] {
        let reason = verdict(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
    // A literal anchor name after a `cd` and a continuation is still judged.
    let cd = "cd ~/.trusty-mpm && sed -i '' \\\n -e s/a/b/ config.toml"; // path-literal: allow (guard input)
    assert!(verdict(&fx, cd).is_some(), "allowed: {cd}");
    let open = "echo $(cat <<'EOF'\nIt's a note.\nEOF\n";
    assert!(verdict(&fx, open).is_some(), "allowed: {open}");
}
