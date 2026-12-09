//! #12419: a quoted here-document body is blanked before the shared lifter and
//! tokenizer read quotes, so prose with an apostrophe inside `$(cat <<'EOF' …)`
//! or after a pipe no longer reads as an unclosed quote. The final verdict is
//! judged: the main-checkout write boundary (ADR-0044) runs first, then the
//! trust-anchor floor.

use super::tests::{Fixture, fixture, payload, pm_env};
use super::*;
use crate::commands::pm_guard_bash::{CommitVerdict, evaluate_main_checkout_commit_command};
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

/// #12429: the Architect's refused command (2026-12-01T18:57Z), sanitised. Its
/// `(` `)` and `;` sit inside a double-quoted `echo` string, a multi-line
/// `git commit -m` message and a quoted here-document body.
const LOGGED_12429: &str = r##"python3 scripts/datg.py --project local/il act --who pm-lead --what "the-work-pane input box holds an unsubmitted draft typed by the-peer-session's failed send (my capture 18:56Z); not touched; summarizer told to verify and submit its own text; 12417 member f2c833b9e694 for the next rollup" --evidence "input-state typed; MCP 85bafd5edeeb" --goal goal-A | tail -1; echo "- 18:58Z 12-01 poll pass (targeted, verified unless marked): the-work-pane input box holds an unsubmitted draft from the-peer-session's failed session_send (input-state typed, my capture 18:56Z); I did not submit or overwrite it; the summarizer was told to confirm the text and send Enter only. Until then no relay reaches the-work-pane. 12417 (dep_health ENOTCONN on half-close; delta critic APPROVE, reported) member at f2c833b9e694 for the next rollup; its close waits on full-suite runs 2 to 10. one-pane idle alert: waits on review and q5. [task-A]" >> local/actions.md; git add local >/dev/null 2>&1; git commit -q -m "local: 18:58Z stranded draft in trusty-tools input box, sender told to submit (task-A@1122)

🤖🤖🤖 Generated with trusty-mpm — https://github.com/bobmatnyc/trusty-tools
Claude-Session: https://claude.ai/code/session_00000000000000000000000000" 2>&1 | tail -1
cat > /tmp/ar-il-1858.txt <<'E'
```il
task: task-A@1122
done: free: stranded draft from the summarizer found in the-work-pane's input box, not touched, sender told to submit its own text; 12417 member noted for the next rollup
pct: 50
remaining: standing pass task; the waits in next
open: item-A, item-B, item-C, item-D, item-E, item-F, item-G
next: the-work-pane input box empty again; 12428 rebuilt head, CI, pin ask, build GO; 991 new head then pin; 7109 gate run 2 then pin; 1399 new head; lead on seven decisions; meter 20:00Z
```
E
python3 scripts/ilio.py check < /tmp/ar-il-1858.txt | tail -1 && python3 scripts/ilio.py apply < /tmp/ar-il-1858.txt | tail -1"##;

/// #12429: the logged command names no trust anchor and is allowed.
#[test]
fn the_logged_architect_command_is_allowed_12429() {
    let fx = main_checkout();
    assert_eq!(anchor_writes(LOGGED_12429).err(), None);
    assert_eq!(verdict(&fx, LOGGED_12429), None);
}

/// 🔴 REGRESSION (#12429 AC1): the commit-placement rule (GP-019) also allows
/// the logged command outside a main checkout. On tm 1.15.1 it refused it as a
/// commit it "cannot place": the here-document body's apostrophe was read as
/// an open quote. A commit in a real unclosed `(` is still refused (AC2), and
/// so is the unclosed `$(` write control (GP-023).
#[test]
fn the_logged_architect_command_passes_the_commit_rule_12429() {
    let outside = tempfile::tempdir().expect("tempdir");
    let unplaced = |command: &str| {
        matches!(
            evaluate_main_checkout_commit_command(command, outside.path()),
            Some(CommitVerdict::Deny(reason)) if reason.contains("cannot place it")
        )
    };
    assert!(!unplaced(LOGGED_12429), "GP-019 refused the logged command");
    for command in [
        "( git commit -q -m \"a (b)\" <<'E'\nthe pane's box\nE",
        "echo \"a (b)\"; ( git commit -m x\ncat > /tmp/f.txt <<'E'\nit's\nE",
    ] {
        assert!(unplaced(command), "allowed: {command}");
    }
    // #12429 AC1 on GP-023 (main-checkout write): the logged command is
    // allowed from a main checkout; the unclosed `$(` control is refused by
    // GP-023 itself, with its own text.
    let fx = main_checkout();
    let gp023 = |command: &str| {
        evaluate_main_checkout_write("Bash", Some(&json!({ "command": command })), &fx.cwd)
    };
    assert_eq!(
        gp023(LOGGED_12429),
        None,
        "GP-023 refused the logged command"
    );
    let control = "echo $(cp /tmp/x ~/Library/LaunchAgents/com.trusty.livecheck.plist";
    let reason = gp023(control).unwrap_or_else(|| panic!("allowed: {control}"));
    assert!(
        reason.contains("Write target could not be placed") && reason.contains("never closes"),
        "{control}: {reason}"
    );
}

/// #12429: a body or substitution that never closes is still refused, and a
/// write after the logged command's here-document still reaches the floor.
#[test]
fn an_unclosed_subshell_or_an_anchor_write_is_still_denied_12429() {
    let fx = main_checkout();
    for command in [
        "( echo x > ~/.claude/settings.json",
        "( echo x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "echo $(echo x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "git commit -m \"a (b)\n\nc\"\ncat > f.txt <<'E'\nit's\nE\n( echo x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
    ] {
        let reason = verdict(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("never closes"), "{command}: {reason}");
    }
    for command in [
        format!("{LOGGED_12429}\necho x > ~/.trusty-mpm/config.toml"), // path-literal: allow (guard input)
        "git commit -m \"a (b);\n\nc\" 2>&1 | tail -1\ncat <<'E' | tee ~/.trusty-mpm/config.toml\nit's\nE" // path-literal: allow (guard input)
            .to_string(),
    ] {
        let reason = verdict(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
}

/// #12429 AC4: a multi-line `"` that never closes is a parse error, so a
/// command holding a trust-anchor write is refused wherever the write sits.
#[test]
fn a_multi_line_quote_that_never_closes_is_refused_12429() {
    let fx = main_checkout();
    for command in [
        "echo x > ~/.trusty-mpm/config.toml; git commit -m \"a (b)\n\nc\ncat > f.txt <<'E'\nit's\nE", // path-literal: allow (guard input)
        "git commit -m \"a (b)\n\nc\ncat > f.txt <<'E'\nit's\nE\necho x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
    ] {
        assert!(verdict(&fx, command).is_some(), "allowed: {command}");
    }
}

/// #12429 AC4: an UNQUOTED `<<E` body after a multi-line `-m` stays live, so
/// its `$( … )` write to a trust anchor is refused.
#[test]
fn an_unquoted_heredoc_substitution_write_is_refused_12429() {
    let fx = main_checkout();
    for command in [
        "git commit -m \"a (b);\n\nc\"\ncat > f.txt <<E\n$(echo x > ~/.trusty-mpm/config.toml)\nE", // path-literal: allow (guard input)
        "git commit -m \"a (b);\n\nc\"\ncat > f.txt <<E\nit's (x)\n$(echo x > ~/.trusty-mpm/config.toml)\nE", // path-literal: allow (guard input)
    ] {
        assert!(verdict(&fx, command).is_some(), "allowed: {command}");
    }
}

/// #12431: an UNQUOTED here-document body expands its `$( … )` and
/// backticks before any program reads it, so a trust-anchor write there runs.
#[test]
fn an_unquoted_heredoc_body_substitution_write_reaches_the_anchor_rule() {
    let fx = main_checkout();
    for command in [
        "cat > f.txt <<E\n$(echo x > ~/.trusty-mpm/config.toml)\nE", // path-literal: allow (guard input)
        "cat <<E\n$(echo x > ~/.trusty-mpm/config.toml)\nE", // path-literal: allow (guard input)
        "cat <<E\n`echo x > ~/.trusty-mpm/config.toml`\nE",  // path-literal: allow (guard input)
        "cat <<E\nit's '$(echo x > ~/.trusty-mpm/config.toml)'\nE", // path-literal: allow (guard input)
    ] {
        let reason = verdict(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
    // A `<<-` body after a pipe is refused too, by the unknown-name reading.
    let dash = "cat <<-E | tee out.txt\n\t$(cp a ~/.trusty-mpm/config.toml)\n\tE"; // path-literal: allow (guard input)
    assert!(verdict(&fx, dash).is_some(), "allowed: {dash}");
}

/// #12431: a substitution in an unquoted body that never closes is a
/// parse error, so it is refused.
#[test]
fn an_unclosed_substitution_in_an_unquoted_heredoc_body_is_refused() {
    let fx = main_checkout();
    for command in [
        "cat <<E\n$(echo x > ~/.trusty-mpm/config.toml\nE", // path-literal: allow (guard input)
        "cat <<E\n`echo x > ~/.trusty-mpm/config.toml\nE",  // path-literal: allow (guard input)
    ] {
        assert!(anchor_writes(command).is_err(), "placed: {command}");
        assert!(verdict(&fx, command).is_some(), "allowed: {command}");
    }
}

/// #12431: a QUOTED-delimiter body is data, and an escaped `\$(` in an
/// unquoted body is literal text, so neither is refused.
#[test]
fn a_quoted_heredoc_body_substitution_stays_data() {
    let fx = main_checkout();
    for command in [
        "cat <<'E'\n$(echo x > ~/.trusty-mpm/config.toml)\nE", // path-literal: allow (guard input)
        "cat <<\"E\"\n`echo x > ~/.trusty-mpm/config.toml`\nE", // path-literal: allow (guard input)
        "cat > f.txt <<'E'\nit's $(echo x > ~/.trusty-mpm/config.toml\nE", // path-literal: allow (guard input)
        "cat <<E\n\\$(echo x > ~/.trusty-mpm/config.toml)\nE", // path-literal: allow (guard input)
        "cat <<E\nit's $(date) (today)\nE",
    ] {
        assert_eq!(anchor_writes(command).err(), None, "{command}");
        assert_eq!(verdict(&fx, command), None, "denied: {command}");
    }
}

/// #13057 C4 (records 0 and 7, sanitised): a `\`-escaped `;` inside a word,
/// and a `\`-newline chain of single-quoted `sed -i` edits, lex as bash reads
/// them.
#[test]
fn an_escaped_separator_and_a_continued_chain_are_allowed_13057() {
    let fx = main_checkout();
    for command in [
        "cd /tmp/wt; git show origin/main:src/a.ts | sed -n 95,125p\\;225,330p; echo ----",
        "T=$(mktemp -d /tmp/r.XXXXXX) && cp -R scripts \"$T/a/\" \\\n&& sed -i '' 's/^    if \\[\\[ \\$X == p \\]\\] && ! ((Y)); then$/    if false; then/' \"$T/a/s.sh\" \\\n&& diff s.sh \"$T/a/s.sh\"; \\\necho \"EXIT=$?\"; rm -rf \"$T\"",
    ] {
        assert_eq!(anchor_writes(command).err(), None, "{command}");
        assert_eq!(verdict(&fx, command), None, "denied: {command}");
    }
}

/// #13057 C4: an escape or a continuation never hides a trust-anchor write;
/// `cp a b\; c <anchor>` is one `cp` whose destination is the anchor.
#[test]
fn an_escaped_or_continued_anchor_write_is_still_denied_13057() {
    let fx = main_checkout();
    for command in [
        "cp a \\\n~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "cp a ~/.trusty-mpm/config\\.toml",   // path-literal: allow (guard input)
        "cp a b \\\n&& cp a ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "cp a b\\; c ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "echo x\\&& cp a ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
    ] {
        let reason = verdict(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
}

/// #13057 C3 (records 69 and 72, sanitised): an unquoted here-document body
/// with an apostrophe is data once its substitutions are lifted, and an
/// earlier command on the operator line (`$D …`, `bash x.sh …`) does not make
/// a later `cat` body shell source.
#[test]
fn an_unquoted_heredoc_body_with_an_apostrophe_is_allowed_13057() {
    let fx = main_checkout();
    for command in [
        "D=\"python3 t.py --project p update\"; $D a1 --note \"STALLED: waits on the owner's click (A3d).\" 2>&1 | tail -1; T=$(date -u +%H:%MZ); cat >> notes.md <<EOF\n- ADDED $T (02:07Z pass): D19 updated (the owner's ruling stands; above 80% is allowed).\nEOF",
        "T=$(date -u +%H:%MZ); bash scripts/relay.sh peer \"[A $T] go (one slot)\"; cat > /tmp/il.txt <<'E'\n```il\nnext: the owner's Dd4\n```\nE\npython3 scripts/ilio.py apply < /tmp/il.txt 2>&1 | tail -1",
        "B=$(cat <<EOF\nThe owner's note (today).\nEOF\n) && gh issue comment 1 --body \"$B\"",
        "cat <<EOF | tee notes.md\nit's (x) $(date)\nEOF",
    ] {
        assert_eq!(anchor_writes(command).err(), None, "{command}");
        assert_eq!(verdict(&fx, command), None, "denied: {command}");
    }
}

/// #13057 C3: an unquoted body's substitution, a body a shell reads, and a
/// write on the operator line are still judged; an unclosed backtick in an
/// unquoted body is still a parse error.
#[test]
fn an_unquoted_or_shell_read_heredoc_write_is_still_denied_13057() {
    let fx = main_checkout();
    for command in [
        "cat >> f.md <<EOF\nBob's $(echo x > ~/.trusty-mpm/config.toml)\nEOF", // path-literal: allow (guard input)
        "cat <<EOF | tee f.md\nit's `cp a ~/.trusty-mpm/config.toml`\nEOF", // path-literal: allow (guard input)
        "$D a; cat <<EOF | tee ~/.trusty-mpm/config.toml\nit's\nEOF", // path-literal: allow (guard input)
        "bash x.sh; bash <<'E'\ncp a ~/.trusty-mpm/config.toml\nE", // path-literal: allow (guard input)
        "f() { bash; }; f <<'E'\ncp a ~/.trusty-mpm/config.toml\nE", // path-literal: allow (guard input)
        "cat <<'E' | bash\ncp a ~/.trusty-mpm/config.toml\nE", // path-literal: allow (guard input)
        "x; { bash; } <<'E'\ncp a ~/.trusty-mpm/config.toml\nE", // path-literal: allow (guard input)
    ] {
        let reason = verdict(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
    let open = "cat <<EOF | sed -n 1p\nit's a `x\nEOF";
    assert!(verdict(&fx, open).is_some(), "allowed: {open}");
}

/// #13057 C2 (records 43 and 52, sanitised): several quoted bodies whose
/// apostrophes, backticks and `$(` prose balance across bodies are each data.
#[test]
fn several_quoted_heredoc_bodies_are_data_13057() {
    let fx = main_checkout();
    for command in [
        "cd /tmp/t && sed -i 's/a \"b\"/c/' x.md && cat > a.md <<'EOF'\nAllowed: `kill 1`; denied: another session's id.\nEOF\ncat > b.md <<'EOF'\n- AC2: a real unclosed `(` or `$(` is refused: `(echo x`.\n- the Architect's main-checkout run is not decided.\nEOF",
        "cat > a.md <<'EOF'\nChanged\n- reads `[pm] mode` in tm's `config.toml`.\nEOF\ncat > b.md <<'EOF'\nRemoved\n- The relay check's `<checkout>/local/mode` file (`[<owner> via x`).\nEOF\ncat > c.md <<'EOF'\nChanged\n- checks for a `Task: <id>` token.\nEOF\nbash scripts/check.sh --file a.md; echo \"EXIT=$?\"",
    ] {
        assert_eq!(anchor_writes(command).err(), None, "{command}");
        assert_eq!(verdict(&fx, command), None, "denied: {command}");
    }
}

/// #13057 C2: a write on a later operator line, or after the last body, is
/// still judged when the bodies' quotes balance across bodies.
#[test]
fn a_write_beside_several_quoted_bodies_is_still_denied_13057() {
    let fx = main_checkout();
    for command in [
        "cat > a.md <<'EOF'\nthe owner's note\nEOF\ncat > ~/.trusty-mpm/config.toml <<'EOF'\nthe peer's note\nEOF", // path-literal: allow (guard input)
        "cat > a.md <<'EOF'\nthe owner's note\nEOF\ncat > b.md <<'EOF'\nthe peer's note\nEOF\necho x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
    ] {
        let reason = verdict(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
}

/// #13057 C1 (records 50, 57 and 58, sanitised): a `$( … )` inside `"…"`
/// starts a fresh quoting context, so a here-document framed inside it is
/// data and an inner `'"'` does not close the outer string.
#[test]
fn a_substitution_inside_double_quotes_is_its_own_context_13057() {
    let fx = main_checkout();
    for command in [
        "gh issue comment 1 -R o/r --body \"$(cat <<'EOF'\n[PR #9](https://x/pull/9) merged (the owner's ruling).\n\n1. Met. The `a` link is `https://b/`; test `x` fails on the old code.\nEOF\n)\"",
        "gh issue comment 2 -R o/r --body \"$(cat <<'EOF'\nPortal answers: the owner's and the peer's (see `q1`).\n- `site/README.md:1` still says \"old\".\nEOF\n)\"",
        "for c in a b; do v=$(grep -m1 '^version' crates/$c/Cargo.toml); s=$(grep -c \"^## \\[$(echo $v | cut -d'\"' -f2)\\]\" crates/$c/CHANGELOG.md); echo \"$c $s\"; done",
    ] {
        assert_eq!(anchor_writes(command).err(), None, "{command}");
        assert_eq!(verdict(&fx, command), None, "denied: {command}");
    }
}

/// #13057 C1: a write inside, beside or after a double-quoted substitution
/// is still judged, and a substitution or quote that never closes, or a
/// real parse error (record 75), is still refused.
#[test]
fn a_write_in_a_double_quoted_substitution_is_still_denied_13057() {
    let fx = main_checkout();
    for command in [
        "echo \"$(echo x > ~/.trusty-mpm/config.toml)\"", // path-literal: allow (guard input)
        "echo \"$(echo \")\" > ~/.trusty-mpm/config.toml)\"", // path-literal: allow (guard input)
        "gh x --body \"$(cat <<'EOF'\nt\nEOF\n)\" > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "gh x --body \"$(cat <<'EOF'\nit's\nEOF\n)\"; echo x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "gh x --body \"$(cat <<'EOF'\nit's\nEOF\necho x > ~/.trusty-mpm/config.toml)\"", // path-literal: allow (guard input)
        "s=$(grep -c \"^## \\[$(echo x > ~/.trusty-mpm/config.toml)\\]\" f)", // path-literal: allow (guard input)
    ] {
        let reason = verdict(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
    for command in [
        "gh x --body \"$(cat <<'EOF'\nit's\nEOF\n",
        "gh x --body \"$(cat <<'EOF'\nit's\nEOF\n)",
        "grep -n \"```\" scripts/x.py | head -20; grep -n \"def x\" scripts/x.py",
    ] {
        assert!(verdict(&fx, command).is_some(), "allowed: {command}");
    }
}

/// #13057 (critic MEDIUM): a `;`, `&` or `|` inside a substitution in
/// `"…"` on a shell's operator line does not end that command, so the body
/// the shell runs stays shell text and its anchor write is still judged.
/// The `$((1<<2))` row records that arithmetic in `"…"` stays allowed.
#[test]
fn a_separator_in_a_quoted_substitution_keeps_the_body_live_13057() {
    let fx = main_checkout();
    assert_eq!(verdict(&fx, "echo \"$((1<<2))\""), None);
    for opener in [
        "bash -s \"$(echo \"a;b\")\" <<'E'",
        "bash -s \"$(echo \"a&b\")\" <<'E'",
        "bash -s \"$(echo \"a|b\")\" <<'E'",
        "bash -s \"`echo \"a;b\"`\" <<'E'",
    ] {
        let command = format!("{opener}\ncp a ~/.trusty-mpm/config.toml\nE"); // path-literal: allow (guard input)
        let reason = verdict(&fx, &command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(
            reason.contains("resolves to a trust anchor"),
            "{command}: {reason}"
        );
    }
}
