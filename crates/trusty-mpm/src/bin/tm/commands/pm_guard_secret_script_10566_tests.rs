//! #10566: a script run inside a command substitution is judged like one run
//! directly. Every fixture is a fake placeholder; nothing is executed.

use super::*;

use std::time::Duration;

use crate::commands::pm_guard_bash::MAX_SUBSTITUTION_DEPTH;
// #10567: the walk no longer uses it, so it is no longer re-exported.
use crate::commands::pm_guard_bash::substitutions::blank_shell_comments;
use crate::commands::pm_guard_secret_script_read::MAX_SCRIPT_BYTES;

/// A Keychain read that prints its value — refused inline (#8596).
const KEYCHAIN_READ: &str = "security find-generic-password -s fake-svc -w\n";

/// Write `body` to `dir/name`.
fn script(dir: &Path, name: &str, body: &str) {
    std::fs::write(dir.join(name), body).expect("write script");
}

/// 🔴 REGRESSION (#10566): a credential-reading script run from a `$( … )`
/// or backtick body — assigned, quoted, nested, or inside a script — refuses
/// with the reason the plain `bash probe.sh` gets, naming the same script.
#[test]
fn a_script_run_in_a_substitution_is_judged_10566() {
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    script(
        dir.path(),
        "outer.sh",
        "T=\"$(bash ./probe.sh)\"\necho \"$T\"\n",
    );
    script(dir.path(), "tick.sh", "T=`bash probe.sh`\necho \"$T\"\n");
    let plain = evaluate_script_body_secret_read("bash probe.sh", dir.path())
        .expect("the plain run refuses");
    for (command, word) in [
        ("T=\"$(bash probe.sh)\"", "probe.sh"),
        ("T=$(bash probe.sh); echo \"$T\"", "probe.sh"),
        ("T=`bash probe.sh`", "probe.sh"),
        ("echo \"$(echo \"$(bash probe.sh)\")\"", "probe.sh"),
        ("T=\"$(sh ./probe.sh)\"", "./probe.sh"),
        ("bash outer.sh", "outer.sh"),
        ("bash tick.sh", "tick.sh"),
    ] {
        let reason = evaluate_script_body_secret_read(command, dir.path()).unwrap_or_default();
        assert!(reason.contains("#8879"), "`{command}` must deny: {reason}");
        assert!(reason.contains(&format!("`{word}`")), "{command}: {reason}");
        assert!(
            reason.contains("runs a credential-reading command"),
            "same rule class as the plain run ({plain}): {reason}"
        );
        assert!(!reason.contains("fake-svc"), "never quotes the body");
    }
}

/// 🔴 REGRESSION (#10566, fail closed): substitutions nested past
/// `MAX_SUBSTITUTION_DEPTH` refuse rather than go unread.
#[test]
fn substitutions_nested_past_the_bound_refuse_10566() {
    let dir = tempfile::tempdir().expect("dir");
    let deep = MAX_SUBSTITUTION_DEPTH + 2;
    let command = format!("echo {}true{}", "$(".repeat(deep), ")".repeat(deep));
    let reason = evaluate_script_body_secret_read(&command, dir.path()).unwrap_or_default();
    assert!(
        reason.contains("nests command substitutions past"),
        "must deny: {reason}"
    );
    let shallow = format!("echo {}true{}", "$(".repeat(4), ")".repeat(4));
    assert_eq!(evaluate_script_body_secret_read(&shallow, dir.path()), None);
}

/// No over-deny (#10566): a substitution running a clean script or no
/// script, a quoted `$(` mention, and a script an earlier stage writes allow.
#[test]
fn a_substitution_with_no_credential_read_allows_10566() {
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "clean.sh", "echo fake-value\n");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    // Residual 10: in a body, a substitution whose literal script is missing.
    script(
        dir.path(),
        "prose.sh",
        "echo \"run `./never-written.sh` later\"\n",
    );
    for command in [
        "bash prose.sh",
        "T=\"$(bash clean.sh)\"; echo \"$T\"",
        "echo \"$(date +%s)\" `pwd`",
        "git commit -m \"$(cat msg.txt)\"",
        "echo 'run $(bash probe.sh) later'",
        "printf 'echo hi' > later.sh; T=\"$(bash later.sh)\"",
    ] {
        assert_eq!(
            evaluate_script_body_secret_read(command, dir.path()),
            None,
            "`{command}` must allow"
        );
    }
}

/// 🔴 REGRESSION (#10566): a backtick pair in a trailing `#` comment is not
/// run, so it is not judged; a `#` inside quotes or a word opens no comment.
#[test]
fn a_substitution_in_a_comment_is_not_run_10566() {
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    let commented = "echo hi  # see `bash probe.sh` and `//`";
    assert_eq!(
        evaluate_script_body_secret_read(commented, dir.path()),
        None
    );
    for command in [
        "echo \"a # b\" $(bash probe.sh)",
        "echo a#b $(bash probe.sh)",
    ] {
        let reason = evaluate_script_body_secret_read(command, dir.path()).unwrap_or_default();
        assert!(
            reason.contains("`probe.sh`"),
            "`{command}` must deny: {reason}"
        );
    }
}

/// Every row refuses through the script-body rule from `dir`, naming `word`.
fn all_name(dir: &Path, rows: &[&str], word: &str) {
    for command in rows {
        let reason = evaluate_script_body_secret_read(command, dir).unwrap_or_default();
        assert!(
            reason.contains(&format!("`{word}`")),
            "`{command}` must deny naming `{word}`: {reason}"
        );
    }
}

/// 🔴 REGRESSION (#10566 round 2, critic 3): a `#` inside `${ }` opens no
/// comment, so the substitution after it is judged.
#[test]
fn a_hash_inside_a_parameter_expansion_opens_no_comment_10566() {
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    all_name(dir.path(), &["echo ${x:- #} $(bash probe.sh)"], "probe.sh");
}

/// 🔴 REGRESSION (#10566 round 2, critic 4): a `#` line inside a multi-line
/// double-quoted string runs its backticks, so it is judged.
#[test]
fn a_backtick_hash_line_in_a_string_is_judged_10566() {
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    script(
        dir.path(),
        "ml.sh",
        "echo \"start\n# `bash probe.sh`\nend\"\n",
    );
    all_name(dir.path(), &["bash ml.sh"], "ml.sh");
}

/// 🔴 REGRESSION (#10566 round 2, critic 5): inside a script body, a
/// substitution's script word that is computed, a variable the guard
/// resolved, a `/dev/fd/` pipe or a glob refuses as unresolvable.
#[test]
fn a_computed_script_in_a_body_substitution_refuses_10566() {
    let dir = tempfile::tempdir().expect("dir");
    for (name, body) in [
        ("a.sh", "B=./b.sh\nT=$(bash \"$B\")\n"),
        ("c.sh", "T=$(bash \"$1\")\n"),
        ("d.sh", "T=$(bash /dev/fd/63)\n"),
        ("e.sh", "T=$(bash ./gen-*.sh)\n"),
    ] {
        script(dir.path(), name, body);
        let reason = evaluate_script_body_secret_read(&format!("bash {name}"), dir.path())
            .unwrap_or_default();
        assert!(
            reason.contains("computed at run time"),
            "`bash {name}` must deny as unresolvable: {reason}"
        );
    }
}

/// 🔴 REGRESSION (#10748): a `/dev/fd/N` script refuses as computed even when
/// the guard's own process has fd N open. The guard used to probe its own fd
/// table, so the `d.sh` row of the test above failed whenever a parallel test
/// held fd 63: the guard read that fd as the script, and the refusal came from
/// another rule with another reason.
#[test]
fn an_fd_pipe_the_guard_has_open_still_refuses_10748() {
    use std::os::unix::io::AsRawFd;
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "clean.sh", "echo fake-value\n");
    let open = std::fs::File::open(dir.path().join("clean.sh")).expect("open");
    let fd = open.as_raw_fd();
    script(dir.path(), "f.sh", &format!("T=$(bash /dev/fd/{fd})\n"));
    let reason = evaluate_script_body_secret_read("bash f.sh", dir.path()).unwrap_or_default();
    assert!(
        reason.contains("computed at run time"),
        "`/dev/fd/{fd}` must deny as unresolvable: {reason}"
    );
    drop(open);
}

/// 🔴 REGRESSION (#10748 round 2, critic): at the top level an interpreted fd
/// pipe refuses as unresolvable however often the command names it. The
/// strict path read `/dev/fd/N` as a literal word, so naming it twice
/// skipped the `Missing` refusal and the call allowed.
#[test]
fn an_fd_pipe_named_twice_at_the_top_level_refuses_10748() {
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "x.sh", "echo fake-value\n");
    for command in [
        "bash /dev/fd/0 < x.sh ; : /dev/fd/0",
        "bash /dev/fd/0",
        "bash /proc/self/fd/0 < x.sh ; : /proc/self/fd/0",
        "bash /dev/fd/3 3< x.sh ; : /dev/fd/3",
        "bash --rcfile /dev/fd/0 x.sh",
    ] {
        let reason = evaluate_script_body_secret_read(command, dir.path()).unwrap_or_default();
        assert!(
            reason.contains("computed at run time"),
            "`{command}` must deny as unresolvable: {reason}"
        );
    }
}

/// 🔴 REGRESSION (#10748 round 2): an fd pipe the pre-#10748 probe would have
/// read — run by its path, behind an inexact wrapper prefix, or in a script
/// body — still refuses. #10672: an fd pipe after the script is its data, so
/// a missing script before one refuses as missing, by its own name.
#[test]
fn an_fd_pipe_after_a_missing_script_refuses_10748() {
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "x.sh", "echo fake-value\n");
    script(dir.path(), "body.sh", "T=$(bash /dev/fd/0)\n");
    for command in [
        "/dev/fd/3 3< x.sh",
        "sudo -u root bash /dev/fd/0 < x.sh",
        "bash body.sh",
        "T=$(/proc/self/fd/3) 3< x.sh",
    ] {
        let reason = evaluate_script_body_secret_read(command, dir.path()).unwrap_or_default();
        // #10567: the bash parser cannot read a bare assignment's `3<`; it refuses.
        assert!(
            reason.contains("computed at run time") || reason.contains("bash parser"),
            "`{command}` must deny as unresolvable: {reason}"
        );
    }
    let reason = evaluate_script_body_secret_read("bash ./missing.sh /dev/fd/0", dir.path())
        .unwrap_or_default();
    assert!(
        reason.contains("the script `./missing.sh`") && reason.contains("does not exist"),
        "a missing script refuses by its own name: {reason}"
    );
    assert_eq!(
        evaluate_script_body_secret_read("bash x.sh /dev/fd/0", dir.path()),
        None,
        "an fd pipe after an existing script is an argument, not the script"
    );
}

/// No over-deny (#10566 round 2): `$(git rev-parse --show-toplevel)`, bare
/// or with a literal `-C`, resolves to the checkout root above the script,
/// so a gate script's `$(bash "$REPO_ROOT/scripts/x.sh")` names a file.
#[test]
fn a_git_toplevel_idiom_resolves_10566() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::create_dir_all(dir.path().join(".git")).expect("git dir");
    let scripts = dir.path().join("scripts");
    std::fs::create_dir_all(&scripts).expect("scripts dir");
    let root = dir.path().display().to_string();
    let path = scripts.join("gate.sh");
    for body in [
        "R=\"$(git rev-parse --show-toplevel)\"\nT=$(bash \"$R/scripts/x.sh\")\n".to_string(),
        format!("T=$(bash \"$(git -C {root}/scripts rev-parse --show-toplevel)/scripts/x.sh\")\n"),
    ] {
        let resolved = resolve_self_paths(&body, &path);
        assert!(
            resolved.contains(&format!("{root}/scripts/x.sh")),
            "{resolved}"
        );
    }
}

/// 🔴 REGRESSION (#10566 round 2, critic 6): an unquoted here-document
/// expands its substitutions; a quoted one does not.
#[test]
fn an_unquoted_heredoc_substitution_is_judged_10566() {
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    all_name(
        dir.path(),
        &["cat <<EOF\n$(bash probe.sh)\nEOF"],
        "probe.sh",
    );
    let quoted = "cat <<'EOF'\n$(bash probe.sh)\nEOF";
    assert_eq!(evaluate_script_body_secret_read(quoted, dir.path()), None);
}

/// 🔴 REGRESSION (#10622): an ANSI-C `$'…'` string holding `\'` ends where
/// the shell ends it, so a `#` inside a later quoted word opens no comment
/// and the substitution after it is judged.
#[test]
fn an_ansi_c_string_keeps_the_comment_scanner_in_step_10622() {
    let line = "echo $'\\'' 'x #y' $(bash probe.sh)";
    assert_eq!(blank_shell_comments(line), line);
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    all_name(dir.path(), &[line], "probe.sh");
    // A real comment after an ANSI-C string is still blanked.
    assert_eq!(
        blank_shell_comments("echo $'a\\'b' # `x`"),
        "echo $'a\\'b'      "
    );
}

/// 🔴 REGRESSION (#10622, fail closed): when the comment scan ends inside an
/// open quote, the text after the last closed line start falls back, and the
/// fallback keeps every `#` line that carries command-substitution syntax and
/// blanks a plain one. A comment before that point is still blanked.
#[test]
fn the_comment_fallback_keeps_a_line_that_runs_code_10622() {
    let text = "# head `a`\necho 'open\n# `x`\n# <(y) >(z)\n# plain\n";
    assert_eq!(
        blank_shell_comments(text),
        "          \necho 'open\n# `x`\n# <(y) >(z)\n\n"
    );
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    script(
        dir.path(),
        "open.sh",
        "echo \"start\n# `bash probe.sh`\nend\"\necho 'open\n",
    );
    all_name(dir.path(), &["bash open.sh"], "open.sh");
}

/// 🔴 REGRESSION (#10622): a bare `$(git rev-parse --show-toplevel)` after a
/// directory change, and any toplevel idiom after a `GIT_*` override or a
/// redefinition of `git`, stays unresolved; a script running through it
/// refuses as computed. A literal `-C` after a `cd` still resolves.
#[test]
fn a_toplevel_after_a_cwd_or_git_change_stays_unresolved_10622() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::create_dir_all(dir.path().join(".git")).expect("git dir");
    let scripts = dir.path().join("scripts");
    std::fs::create_dir_all(&scripts).expect("scripts dir");
    let root = dir.path().display().to_string();
    let path = scripts.join("gate.sh");
    let bare = "R=\"$(git rev-parse --show-toplevel)\"\nT=$(bash \"$R/scripts/x.sh\")\n";
    let with_c = format!("T=$(bash \"$(git -C {root} rev-parse --show-toplevel)/scripts/x.sh\")\n");
    let target = format!("{root}/scripts/x.sh");
    for prefix in [
        "cd /fake-elsewhere\n",
        "pushd /fake-elsewhere\n",
        "export GIT_DIR=/fake-elsewhere/.git\n",
        "GIT_WORK_TREE=/fake-elsewhere\n",
        "git() { echo /fake-elsewhere; }\n",
        "function git { echo /fake-elsewhere; }\n",
        "alias git=fake-git\n",
        "PATH=/fake-bin:$PATH\n",
    ] {
        let resolved = resolve_self_paths(&format!("{prefix}{bare}"), &path);
        assert!(!resolved.contains(&target), "{prefix:?}: {resolved}");
    }
    for prefix in [
        "export GIT_DIR=/fake-elsewhere/.git\n",
        "alias git=fake-git\n",
    ] {
        let resolved = resolve_self_paths(&format!("{prefix}{with_c}"), &path);
        assert!(!resolved.contains(&target), "{prefix:?}: {resolved}");
    }
    // No over-deny: a comment naming `cd`, and an absolute `-C` after a `cd`.
    for body in [
        format!("# cd first\n{bare}"),
        format!("cd /fake-elsewhere\n{with_c}"),
    ] {
        assert!(resolve_self_paths(&body, &path).contains(&target), "{body}");
    }
    std::fs::write(scripts.join("x.sh"), "echo fake-value\n").expect("write x.sh");
    std::fs::write(&path, format!("cd /fake-elsewhere\n{bare}")).expect("write gate.sh");
    let reason =
        evaluate_script_body_secret_read("bash scripts/gate.sh", dir.path()).unwrap_or_default();
    assert!(
        reason.contains("computed at run time"),
        "must deny: {reason}"
    );
}

/// 🔴 REGRESSION (#10622 round 2): `$$` is the pid parameter, so a `'` after
/// it opens a plain single-quoted string; a later double-quoted region that
/// holds a `#` and a substitution is not a comment, and is judged.
#[test]
fn a_pid_expansion_before_a_plain_string_keeps_the_scanner_in_step_10622() {
    let line = "echo $$'a\\' \"b ' # $(bash probe.sh)\"";
    assert_eq!(blank_shell_comments(line), line);
    let dir = tempfile::tempdir().expect("dir");
    script(dir.path(), "probe.sh", KEYCHAIN_READ);
    all_name(dir.path(), &[line], "probe.sh");
}

/// A checkout root (a `.git` entry) holding `scripts/`, and the path
/// `{root}/scripts/x.sh` a resolved toplevel idiom names.
fn checkout() -> (tempfile::TempDir, PathBuf, String) {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::create_dir_all(dir.path().join(".git")).expect("git dir");
    let scripts = dir.path().join("scripts");
    std::fs::create_dir_all(&scripts).expect("scripts dir");
    let target = format!("{}/scripts/x.sh", dir.path().display());
    (dir, scripts, target)
}

/// A line running `x.sh` through the bare toplevel idiom.
const RUN_X: &str = "T=\"$(bash \"$(git rev-parse --show-toplevel)/scripts/x.sh\")\"\n";

/// 🔴 REGRESSION (#10622 round 2): a bare toplevel idiom stays unresolved
/// when a directory change can run before it at run time — the idiom in a
/// function or loop with a `cd` anywhere — or when the directory change or
/// the git redefinition is spelled with quotes or backslashes. A `cd` after
/// a top-level idiom still resolves.
#[test]
fn a_toplevel_run_later_or_spelled_in_quotes_stays_unresolved_10622() {
    let (_dir, scripts, target) = checkout();
    let path = scripts.join("gate.sh");
    for body in [
        format!("top() {{\n  {RUN_X}}}\ncd /fake-elsewhere\ntop\n"),
        format!("for d in a b; do\n  {RUN_X}  cd /fake-elsewhere\ndone\n"),
        format!("\"cd\" /fake-elsewhere\n{RUN_X}"),
        format!("\\cd /fake-elsewhere\n{RUN_X}"),
        format!("'pushd' /fake-elsewhere\n{RUN_X}"),
        format!("alias g\\it=fake-git\n{RUN_X}"),
        format!("{RUN_X}alias \"git\"=fake-git\n"),
    ] {
        let resolved = resolve_self_paths(&body, &path);
        assert!(!resolved.contains(&target), "{body:?} must stay unresolved");
    }
    let top_level = format!("{RUN_X}cd /fake-elsewhere\n");
    assert!(resolve_self_paths(&top_level, &path).contains(&target));
}

/// 🔴 REGRESSION (#10622 round 2): a `GIT_*` assignment on the invoking
/// command, or exported by a parent script, reaches the script it runs, so
/// that script's toplevel idiom stays unresolved and the run refuses.
#[test]
fn a_toplevel_inherits_the_invoking_git_environment_10622() {
    let (dir, scripts, _) = checkout();
    std::fs::write(scripts.join("x.sh"), "echo fake-value\n").expect("write x.sh");
    std::fs::write(scripts.join("gate.sh"), RUN_X).expect("write gate.sh");
    script(
        dir.path(),
        "outer.sh",
        "export GIT_DIR=/fake-elsewhere/.git\nbash scripts/gate.sh\n",
    );
    assert_eq!(
        evaluate_script_body_secret_read("bash scripts/gate.sh", dir.path()),
        None
    );
    for command in [
        "GIT_DIR=/fake-elsewhere/.git bash scripts/gate.sh",
        "export GIT_WORK_TREE=/fake-elsewhere; bash scripts/gate.sh",
        "bash outer.sh",
    ] {
        let reason = evaluate_script_body_secret_read(command, dir.path()).unwrap_or_default();
        assert!(
            reason.contains("computed at run time"),
            "`{command}` must deny: {reason}"
        );
    }
}

/// One toplevel idiom line, the unit the scaling checks below repeat.
const TOPLEVEL_LINE: &str = "echo \"$(git rev-parse --show-toplevel)\"\n";

/// The large input is this many times the small one (#12401).
const SIZE_FACTOR: usize = 4;

/// Timed rounds per size; each round times the small input, then the large.
const SCALING_ROUNDS: usize = 5;

/// The small and large idiom bodies; the large one fills the script size cap.
fn scaling_bodies() -> (String, String) {
    let large = MAX_SCRIPT_BYTES as usize / TOPLEVEL_LINE.len() - 1;
    (
        TOPLEVEL_LINE.repeat(large / SIZE_FACTOR),
        TOPLEVEL_LINE.repeat(large),
    )
}

/// Fastest time of `run` over `small` and over `large`, sampled interleaved.
///
/// Why (#12401): two back-to-back min-of-3 blocks let a load burst land on one
/// size only; CI saw a linear resolver at ratio 3.02 that way.
/// What: [`SCALING_ROUNDS`] rounds, each timing `small` then `large`, keeping
/// each size's minimum, so a burst inflates both sizes or neither.
/// Test: `a_body_full_of_toplevel_idioms_resolves_in_linear_time_10622`,
/// `the_scaling_check_flags_a_quadratic_stand_in_12401`.
fn interleaved_min_times<T>(
    small: &str,
    large: &str,
    run: impl Fn(&str) -> T,
) -> (Duration, Duration) {
    let time = |body: &str| {
        let started = std::time::Instant::now();
        // Dropped at the closure's end, outside the timed span.
        let _out = std::hint::black_box(run(body));
        started.elapsed()
    };
    (0..SCALING_ROUNDS).fold((Duration::MAX, Duration::MAX), |(s, l), _| {
        let s = s.min(time(small));
        (s, l.min(time(large)))
    })
}

/// The time ratio when `large` grew super-linearly from `small`, else `None`.
///
/// Why (#12401): linear growth gives a ratio near [`SIZE_FACTOR`] (4) and
/// quadratic near its square (16); the bound is their geometric mean (8), so
/// either side needs a 2x timing error to be misjudged. A `large` under 5 ms is
/// too short to judge and passes.
/// Test: `a_body_full_of_toplevel_idioms_resolves_in_linear_time_10622`,
/// `the_scaling_check_flags_a_quadratic_stand_in_12401`.
fn super_linear_ratio(small: Duration, large: Duration) -> Option<f64> {
    let ratio = large.as_secs_f64() / small.as_secs_f64().max(f64::EPSILON);
    let bound = (SIZE_FACTOR as f64).powf(1.5);
    (large >= Duration::from_millis(5) && ratio >= bound).then_some(ratio)
}

/// 🔴 REGRESSION (#10622 round 2, bounded time).
/// Why: a quadratic resolver lets a near-cap script stall the guard (#10622).
/// What: growing the idiom count 4x to the size cap must not grow the time 8x.
/// Test: this test; `the_scaling_check_flags_a_quadratic_stand_in_12401` shows
/// the same check rejects quadratic growth.
#[test]
fn a_body_full_of_toplevel_idioms_resolves_in_linear_time_10622() {
    let (_dir, scripts, target) = checkout();
    let (script, root) = (
        scripts.join("gate.sh"),
        target.trim_end_matches("/scripts/x.sh"),
    );
    let (small_body, large_body) = scaling_bodies();
    for body in [&small_body, &large_body] {
        let lines = body.matches(TOPLEVEL_LINE).count();
        let resolved = resolve_self_paths(body, &script);
        assert_eq!(
            resolved.matches(root).count(),
            lines,
            "every idiom resolves"
        );
    }
    // #12401: interleaved min-of-5 at N and 4N, judged against 4^1.5, replaces
    // the min-of-3 N/2N ratio (#12241) a loaded runner pushed to 3.02.
    let (small, large) =
        interleaved_min_times(&small_body, &large_body, |b| resolve_self_paths(b, &script));
    let verdict = super_linear_ratio(small, large);
    eprintln!("#12401 t(n)={small:?} t({SIZE_FACTOR}n)={large:?} super_linear={verdict:?}");
    assert!(
        verdict.is_none(),
        "t(n)={small:?}, t({SIZE_FACTOR}n)={large:?}: ratio {verdict:?} is super-linear"
    );
}

/// A deliberately quadratic stand-in: copies the body prefix before every
/// line, the shape of a resolver that rescans from the top per idiom.
fn quadratic_stand_in(body: &str) -> usize {
    body.match_indices('\n')
        .map(|(end, _)| std::hint::black_box(body[..end].to_owned()).len())
        .sum()
}

/// #12401: the check the linear-time test relies on still catches quadratic
/// growth over the same inputs, so the load tolerance did not blind it.
#[test]
fn the_scaling_check_flags_a_quadratic_stand_in_12401() {
    let (small_body, large_body) = scaling_bodies();
    let (small, large) = interleaved_min_times(&small_body, &large_body, quadratic_stand_in);
    let verdict = super_linear_ratio(small, large);
    eprintln!(
        "#12401 stand-in t(n)={small:?} t({SIZE_FACTOR}n)={large:?} super_linear={verdict:?}"
    );
    assert!(
        verdict.is_some(),
        "a quadratic stand-in must be flagged: t(n)={small:?}, t({SIZE_FACTOR}n)={large:?}"
    );
}

/// 🔴 REGRESSION (#10622 round 3): a shell start-up file — a `BASH_ENV`,
/// `ENV` or `ZDOTDIR` assignment, or the `--rcfile` / `--init-file` option —
/// in a script body or on the invoking command counts as a git or directory
/// change, so a toplevel idiom, bare or with `-C`, stays unresolved.
#[test]
fn a_shell_startup_file_counts_as_a_git_or_cwd_change_10622() {
    let (dir, scripts, target) = checkout();
    let path = scripts.join("gate.sh");
    let with_c = format!(
        "T=\"$(bash \"$(git -C {} rev-parse --show-toplevel)/scripts/x.sh\")\"\n",
        dir.path().display()
    );
    for prefix in [
        "export BASH_ENV=/fake-elsewhere/rc\n",
        "ENV=/fake-elsewhere/rc\n",
        "ZDOTDIR=/fake-elsewhere\n",
        "bash --rcfile /fake-elsewhere/rc -c true\n",
        "bash --init-file /fake-elsewhere/rc -c true\n",
    ] {
        for idiom in [RUN_X, with_c.as_str()] {
            let resolved = resolve_self_paths(&format!("{prefix}{idiom}"), &path);
            assert!(!resolved.contains(&target), "{prefix:?} {idiom:?}");
        }
    }
    std::fs::write(scripts.join("x.sh"), "echo fake-value\n").expect("write x.sh");
    std::fs::write(&path, RUN_X).expect("write gate.sh");
    assert_eq!(
        evaluate_script_body_secret_read("bash scripts/gate.sh", dir.path()),
        None
    );
    for command in [
        "BASH_ENV=/fake-elsewhere/rc bash scripts/gate.sh",
        "export ENV=/fake-elsewhere/rc; bash scripts/gate.sh",
    ] {
        let reason = evaluate_script_body_secret_read(command, dir.path()).unwrap_or_default();
        assert!(
            reason.contains("computed at run time"),
            "`{command}` must deny: {reason}"
        );
    }
}
