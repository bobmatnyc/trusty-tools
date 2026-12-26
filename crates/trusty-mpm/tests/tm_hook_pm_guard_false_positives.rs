//! End-to-end proof that the reported `pm_guard` FALSE POSITIVES are gone from
//! the real binary (#7498, #7479, #7499) — and that two more (#7477, #7436)
//! never reached it (issue #6982's finding, re-confirmed here).
//!
//! Why: the unit rows in
//! `commands::pm_guard_bash::false_positive_tests` prove the policy, but the
//! thing an agent actually hits is `tm hook --pm-guard` reading a `PreToolUse`
//! payload on stdin. Every one of these five issues was reported against a
//! LIVE binary, so the fix is only credible when the same stdin → classify →
//! stdout path answers ALLOW. This file is separate from the older
//! `tm_hook_pm_guard.rs` so the false-positive corpus stays one readable
//! catalogue rather than an append to a 4,000-line neighbour.
//! What: spawns the built `tm` binary against an unreachable daemon URL, writes
//! one `PreToolUse` payload, and asserts ALLOW (empty stdout) or DENY (one JSON
//! line carrying `permissionDecision: "deny"`). Each issue contributes the
//! reported command verbatim plus the deny that bounds the fix.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_pm_guard_false_positives::`.

use crate::common;

use std::io::Write;
use std::process::Stdio;

/// The daemon URL every spawn here pins: nothing listens on port 1, so the
/// best-effort audit POST on a deny path fails fast on a refused connection
/// rather than on a timeout. Same value and same reason as
/// `tm_hook_pm_guard.rs`; an integration test binary cannot import a sibling
/// test binary's helpers, so the minimal spawn shape is restated rather than
/// shared.
const UNREACHABLE_DAEMON: &str = "http://127.0.0.1:1";

/// Run `tm hook --pm-guard` over one `PreToolUse` payload and return stdout.
///
/// Why: the one place this file scrubs the environment. Each of the five
/// operator escape hatches below would turn every assertion in this file into a
/// tautology if it leaked in from the runner.
/// What: spawns the built binary, writes `stdin_json`, and asserts the
/// fail-open contract (`exit 0`, always) before handing back stdout. `HOME` is
/// pinned to a caller-supplied temporary directory so the per-turn budget
/// counter can never touch the developer's real `$HOME`.
/// Test: every assertion below routes through it.
fn run_pm_guard(stdin_json: &str, home: &std::path::Path) -> String {
    let mut command = common::tm_command_in(home);
    command
        .args(["--url", UNREACHABLE_DAEMON, "hook", "--pm-guard"])
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT")
        .env_remove("TRUSTY_MPM_PM_UNRESTRICTED")
        .env_remove("TRUSTY_MPM_PM_DENY_BY_DEFAULT")
        .env_remove("TM_MANAGED_SESSION_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .expect("failed to spawn `tm hook --pm-guard`");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(stdin_json.as_bytes())
        .expect("write stdin");
    let output = child
        .wait_with_output()
        .expect("wait for tm hook --pm-guard");
    assert!(
        output.status.success(),
        "tm hook --pm-guard must always exit 0 (fail-open): status={:?} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("stdout is utf8");
    common::assert_pm_guard_refusals_prefixed(&stdout);
    stdout
}

/// A `PreToolUse` Bash payload carrying `command`.
fn bash_payload(command: &str) -> String {
    let input = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": command },
    });
    input.to_string()
}

/// A fresh scratch `$HOME` whose config pins `disk.max_usage_pct: 100`.
///
/// Why: the `git worktree add` rows here reach the #7497 disk gate, which reads
/// the host volume. Left at the 90% default, a nearly full disk turned an
/// expected ALLOW into a disk-usage DENY, and let an expected DENY pass for the
/// disk reason instead of the secret-path one.
fn guard_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("tempdir");
    common::write_disk_threshold(home.path(), 100);
    home
}

// #10429: a destination the guard resolves on disk; a host `/tmp/x` file must not decide it.
/// A temp directory and the path `<dir>/x` inside it, which does not exist.
fn scratch() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let x = dir.path().join("x").display().to_string();
    (dir, x)
}

/// Assert the guard ALLOWED `command` — an allow prints nothing at all.
fn assert_allowed(command: &str) {
    let home = guard_home();
    let stdout = run_pm_guard(&bash_payload(command), home.path());
    assert_eq!(
        stdout.trim(),
        "",
        "expected ALLOW (empty stdout) for: {command}\ngot: {stdout}"
    );
}

/// Assert the guard DENIED `command`, with a non-empty reason.
fn assert_denied(command: &str) {
    let home = guard_home();
    let stdout = run_pm_guard(&bash_payload(command), home.path());
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "a deny must print exactly one JSON line for {command}, got: {stdout:?}"
    );
    let parsed: serde_json::Value =
        serde_json::from_str(lines[0]).expect("deny stdout must be valid JSON");
    assert_eq!(parsed["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(
        parsed["hookSpecificOutput"]["permissionDecision"], "deny",
        "expected a DENY for: {command}\ngot: {stdout}"
    );
    assert!(
        parsed["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .is_some_and(|r| !r.is_empty()),
        "deny must carry a non-empty reason for: {command}"
    );
}

/// #7498: the issue's repro commands allow through the real binary.
#[test]
fn pm_guard_allows_a_one_character_glob_fragment_in_a_search_argument() {
    assert_allowed(r#"gh issue list --search "\s* guard" --state all"#);
    assert_allowed(r"grep -cvE '^\s*(//|\*|/\*|\*/|$)' crates/trusty-mpm/src/lib.rs");
    assert_allowed("gh issue list --search 's* guard' --state all");
}

/// #7479: a placeholder env file is readable and appendable through the real
/// binary.
#[test]
fn pm_guard_allows_reading_and_appending_a_placeholder_env_file() {
    assert_allowed("cat apps/advisor/.env.example");
    assert_allowed(r"printf 'KEY=\n' >> apps/advisor/.env.example");
    assert_allowed("cat .env.sample");
    assert_allowed("cat .env.template");
}

/// #7499: a Go-template `--format` argument allows through the real binary.
#[test]
fn pm_guard_allows_a_go_template_format_argument() {
    assert_allowed("docker images --format '{{.Repository}}:{{.Tag}}'");
    assert_allowed("docker ps --format '{{.ID}}'");
    assert_allowed("docker inspect --format '{{.Created}}' abc123");
}

/// #7477 and #7436: the shapes both issues report as refused ALLOW here.
///
/// Why: the refusal text those issues quote is emitted by the Claude Code
/// binary, not by `tm` — the string "too complex to verify that it stays inside
/// the worktree" is absent from the `tm` binary and present in the harness. A
/// change to this guard could not have fixed either issue, and this row is what
/// a future reporter should re-run before routing a third one here (#6982).
/// 2026-09-16: the eight shapes refused live in the isolation worktree that
/// extended this catalogue are here too — a bare `ls`, `cargo --version` and
/// `git log --oneline -5` name no path to verify and were refused anyway, in
/// the same minutes `echo hello` and `pwd` ran. The unit catalogue is
/// `false_positive_tests::harness_refusals_are_not_this_guard`.
///
/// The write-shaped BOUND on these rows lives there, not here. A shell write is
/// a `SHELL_EDIT_REASON` deny, which the #2918 budget gate makes eligible for
/// the first `DEFAULT_FILE_CHANGE_BUDGET` calls of a turn-window — so the
/// binary ALLOWS `ls -la > listing.txt` on a fresh session and stdout cannot
/// distinguish it from a read-only allow.
/// `false_positive_tests::a_write_shaped_command_is_refused_on_all_fifty_rounds`
/// asserts the classification itself instead, which is the thing a later edit
/// could widen.
#[test]
fn pm_guard_allows_every_shape_the_harness_refused_as_unverifiable() {
    assert_allowed("ls apps");
    assert_allowed("ls -la");
    assert_allowed("grep -rl healthz services");
    assert_allowed("grep -n healthz docs/specs/domain-service-shell.md");
    assert_allowed(
        r#"grep -E "^test result" /private/tmp/claude-502/proj/sess/scratchpad/gate-7359.txt"#,
    );
    // #7477, 2026-09-16.
    assert_allowed("ls");
    assert_allowed("cat -n crates/trusty-mpm/src/bin/tm/commands/pm_guard_bash/mod.rs");
    assert_allowed("grep -rln healthz services");
    assert_allowed("find crates/trusty-mpm/src/bin/tm/commands/pm_guard_bash -maxdepth 1 -type f");
    assert_allowed("cargo --version");
    assert_allowed("git log --oneline -5");
}

/// #7477 and #7436: one command gets the same verdict across SEPARATE
/// `tm hook --pm-guard` processes.
///
/// Why: both issues report a verdict FLIPPING between tool calls, which are
/// separate `tm hook` invocations — separate processes, separate `RandomState`
/// seeds, separate environments. A single-process loop cannot speak to that, so
/// this row spawns the real binary repeatedly and asserts the answer is stable
/// across process boundaries. Twelve spawns is the most this can cost without
/// the row becoming the slowest test in the crate; each takes ~60ms.
/// What: runs one allowed and one denied command six times each and asserts
/// every run matches the first.
#[test]
fn pm_guard_gives_one_command_the_same_verdict_across_separate_processes() {
    let home = tempfile::tempdir().expect("tempdir");
    for command in ["grep -rl healthz services", "cat .env"] {
        let payload = bash_payload(command);
        let first = run_pm_guard(&payload, home.path());
        for round in 1..6 {
            let again = run_pm_guard(&payload, home.path());
            assert_eq!(
                again, first,
                "verdict changed in process {round} for: {command}"
            );
        }
    }
}

/// #7479 review round: the placeholder exemption covers the dotenv family only.
///
/// Why: the first round exempted `*.example`/`*.sample`/`*.template` on every
/// family, so `cat id_rsa.sample` and `cat secrets.example` went DENY to ALLOW
/// — a convention neither #7479 nor its reporter asked for, on the two families
/// where a misnamed file leaks a key rather than a variable name.
#[test]
fn pm_guard_exempts_only_the_dotenv_family_as_a_placeholder() {
    assert_allowed("cat .env.example");
    assert_denied("cat id_rsa.sample");
    assert_denied("cat secrets.example");
}

/// #7499 review round: a Bash sequence group is expanded, not read as literal.
///
/// Why: the first round read every comma-free group as literal text, which
/// dropped the one coverage `origin/main` had of a degenerate sequence —
/// `cat .en{v..v}`, which a shell expands to `cat .env`.
#[test]
fn pm_guard_denies_a_sequence_group_that_expands_onto_a_secret() {
    assert_denied("cat .en{v..v}");
    assert_denied("cat .en{u..v}");
    assert_denied("cat id_rs{a..c}");
    assert_allowed("for i in {1..5}; do echo $i; done");
    assert_allowed("echo {a..e}");
}

/// The denies these three fixes must not weaken, through the real binary.
///
/// Why: every row above withdraws a refusal, and a withdrawal is only correct
/// while the target it was protecting still denies. Keeping the pair in ONE
/// test is what stops a later edit from relaxing the allow side alone.
#[test]
fn pm_guard_still_denies_a_real_secret_file_and_a_real_brace_alternation() {
    // #7479: every `.env` spelling that is not a placeholder.
    assert_denied("cat .env");
    assert_denied("cat .env.local");
    assert_denied("cat .env.production");
    assert_denied("cat .env.example.bak");
    // #7498: a glob that really does target a family by name, and a literal.
    assert_denied("cat *.env");
    assert_denied("cat ./secrets*");
    assert_denied("cat id_rsa");
    assert_denied("cat terraform.tfvars");
    // #7499: a brace group that is a real alternation still resolves, and a
    // shape the expander cannot read still fails closed.
    assert_denied("cat {.env,.env.prod}");
    assert_denied("cat .{e:x,{y,env}}");
}

/// #7533: the shapes the issue reports that ALLOW through the real binary.
///
/// Why: every row here DENIED on 53f952346 — a word family followed by a
/// sentence's full stop read as an extension, and a `git worktree add` ref
/// read as a path. The Markdown-emphasis half of the report is NOT here: two
/// attempts to exempt it were both fail-open, and the deliberate answer is
/// that it stays denied — see
/// `pm_guard_still_denies_the_markdown_emphasis_fragment_7533` below.
#[test]
fn pm_guard_allows_the_prose_and_ref_shapes_7533() {
    // A word family ending a sentence.
    assert_allowed("echo 'the bearer token.'");
    assert_allowed("cat <<'EOF' > note.md\nA bearer token. And more prose.\nEOF");
    // A ref-naming git call, including the shape the issue's closure names.
    assert_allowed("git worktree add .worktrees/x docs/secrets-integration-spec");
    assert_allowed("git checkout -b docs/secrets-integration-spec");
    assert_allowed("git branch --list 'docs/secrets*'");
}

/// #7533's bound: what each withdrawal was protecting still denies.
///
/// Why: a one-literal glob allows only because the already-allowed bare `*`
/// reaches a superset of it, and `*` reaches no dotfile — so the dot-leading
/// globs are outside the concession and keep their deny. The extension
/// narrowing touches only the three families whose core is an English word.
#[test]
fn pm_guard_still_denies_what_the_7533_withdrawals_protected() {
    assert_denied("cat .e*");
    assert_denied("cat .en?");
    assert_denied("cat ./.*rc");
    assert_denied("cat id_rs?");
    assert_denied("cat *nv");
    // #7533 review round, CRITICAL: a ONE-literal glob whose literal completes
    // a family core is not exempt. Each row denied at merge-base 53f952346,
    // allowed at cc71b01b8, and denies again here.
    assert_denied("cat *a");
    assert_denied("cat *e");
    assert_denied("cat *n");
    assert_denied("cat ~/.ssh/*a");
    assert_denied("cp ~/.ssh/*a /tmp/x");
    assert_denied("grep -l pattern ~/.ssh/*a");
}

/// #7533 review round 2: the Markdown-emphasis fragment stays DENIED, through
/// the real binary.
///
/// Why: the second cut exempted an UPPER-CASE one-literal glob, arguing it
/// could not complete a lower-case denylist core. A glob does not expand onto
/// a core, it expands onto a FILE, and `*M` reaches `server.PEM`
/// byte-literally — so the exemption surrendered the whole upper-case half of
/// every family. Every row here ALLOWED at c02a33fcf.
/// What: the reported fragment plus the five letters the review round measured
/// against real upper-case files, and the three that reach no family in either
/// case and must still allow.
#[test]
fn pm_guard_still_denies_the_markdown_emphasis_fragment_7533() {
    // #10685: quoted in a printer-only command the fragment is inert text;
    // unquoted, or beside a reader, it still denies.
    assert_allowed("echo '**A pipe confirms nothing at all.**'");
    assert_denied("echo '**A pipe confirms nothing at all.**' | cat");
    assert_denied("echo **A");
    // #7833: a quoted body `cat` writes to a file is never globbed.
    assert_allowed("cat <<'EOF' > note.md\n**A short note.**\nEOF");
    for glob in ["*M", "*Y", "*S", "*N", "*C"] {
        assert_denied(&format!("cat ~/.ssh/{glob}"));
    }
    // No core carries `q`, `z` or `7` in either case, so these still allow —
    // and they do so through the ordinary overlap check, with no exemption.
    for glob in ["*Q", "*Z", "*7"] {
        assert_allowed(&format!("echo {glob}"));
    }
    assert_denied("cat secrets.txt");
    assert_denied("cat id_rsa.");
    assert_denied("git worktree add .worktrees/x .env");
    assert_denied("git worktree add .worktrees/x config/credentials");
}

/// The guard's stdout, trimmed, for a `gcp-ops` agent's Bash `command` (#8110).
fn gcp_ops_stdout(command: &str) -> String {
    let home = guard_home();
    let payload = serde_json::json!({
        "agent_id": "agent-8110",
        "agent_type": "gcp-ops",
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": command },
    });
    run_pm_guard(&payload.to_string(), home.path())
        .trim()
        .to_string()
}

/// #9001 case 3: the reported shapes allow through the real binary.
#[test]
fn pm_guard_allows_the_9001_false_positives() {
    assert_allowed("gh issue list -R o/r --search \".env.*\" --state all");
    assert_allowed(
        "for k in \"8902\" \".env.*\" \"mysql\"; do echo \"== $k\"; gh issue list -R o/r \
         --search \"$k\" --state all --limit 15 --json number,title \
         --jq '.[]|\"#\\(.number) \\(.title)\"'; done",
    );
}

/// #9001: the deny bounding each case still holds through the real binary.
#[test]
fn pm_guard_still_denies_the_9001_bounds() {
    assert_denied("mysql -e \"SELECT LOAD_FILE('/srv/app/.env.production')\"");
    assert_denied("mysql -e '\\! cat .*'");
    assert_denied("mysql -e 'system cat .*v'");
    assert_denied("mysql -e 'system cat .*rc'");
    assert_denied("gh issue create --title x --body-file .env");
    assert_denied("for k in .env.*; do gh issue list --search \"$k\"; cat \"$k\"; done");
    assert_denied("gh api -X DELETE repos/o/r/actions/secrets/NAME");
    // #10567: every `$'…'` quote stays refused (df-D8r).
    assert_denied(r"grep -c $'\x1b' x.log");
    assert_denied(r"grep -c $'\u001b' x.log");
}

/// 🔴 REGRESSION (#7190, #9006, #8110, #8093): each reported shape allows
/// through the real binary. Every row was denied on origin/main.
#[test]
fn pm_guard_allows_the_b2_false_positives() {
    assert_allowed("python3 - <<'PY'\nprint('It\\'s time to find it')\nPY");
    assert_allowed(
        "python3 - <<'EOF'\np = 'docs/notes.md'\ns = open(p).read()\n\
         print('it's d[k] x[0]')\nopen(p, 'w').write(s.replace('old', 'new'))\nEOF",
    );
    // The PM may not fetch at all (P-network), so the #8110 row is a gcp-ops
    // agent's, as reported.
    assert_eq!(
        gcp_ops_stdout(
            "curl -s -H \"Authorization: Bearer $TOK\" https://oauth2.googleapis.com/tokeninfo"
        ),
        ""
    );
    assert_allowed("cd crates/trusty-common/src/secrets && ls");
    assert_allowed("git checkout feat/7521-secrets-token");
    // Absolute, so the #7122 worktree-destination rule never sees a worktree
    // when the suite itself runs inside one; the source must exist (#8093).
    let tree = tempfile::tempdir().expect("tempdir");
    let state = tree.path().join("terraform.tfstate");
    std::fs::write(&state, "{}").expect("state");
    assert_allowed(&format!(
        "cp {0} {0}.20260915-pre-490-rollout.backup",
        state.display()
    ));
    // #7833: `cat` writing a quoted here-document body to a file.
    assert_allowed("cat > /tmp/s.py <<'EOF'\nprint(r.key)\nEOF");
}

/// #7833: a quoted here-document appended to a relative source file, judged
/// against the payload's own `cwd` and not the one `cargo test` inherited.
///
/// Why: the row first ran with no payload `cwd`, so `tm` inherited cargo's. A CI
/// clone is a main checkout and the ADR-0044 source-write rule denied it, while
/// a local run under `.claude/worktrees/` allowed it. The pair pins both rules.
/// What: the same command allows in a tempdir that is no repo and denies, with
/// the ADR-0044 reason, in one holding a `.git` directory.
/// Test: itself.
#[test]
fn pm_guard_heredoc_append_follows_the_payload_cwd_not_the_inherited_one_7833() {
    let command = "cat >> tests/test_sanitized_dataset.py <<'EOF'\nrows.append({\"id\": 1})\nEOF";
    let no_repo = tempfile::tempdir().expect("tempdir");
    let stdout = pm_guard_stdout_in(command, no_repo.path());
    assert_eq!(stdout.trim(), "", "expected ALLOW outside a repo: {stdout}");
    let main_checkout = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(main_checkout.path().join(".git")).expect(".git dir");
    let stdout = pm_guard_stdout_in(command, main_checkout.path());
    assert!(stdout.contains("\"deny\""), "expected DENY: {stdout}");
    assert!(
        stdout.contains("ADR-0044"),
        "expected the ADR-0044 reason: {stdout}"
    );
}

/// #7190, #9006, #8110, #8093, #8520, #8660: the deny bounding each fix still
/// holds through the real binary.
#[test]
fn pm_guard_still_denies_the_b2_bounds() {
    assert_denied("eval \"$(cat <<'PY'\nrm -rf /\nPY\n)\"");
    assert_denied("read x <<'PY'\nrm -rf /\nPY\neval \"$x\"");
    assert_denied(
        "G=g H=h python3 - <<'EOF'\nprint('it\\'s')\n\
         os.system(\"$G$H api -X DELETE repos/o/r/actions/secrets/X\")\nEOF",
    );
    let metadata = gcp_ops_stdout(
        "curl http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token",
    );
    assert!(metadata.contains("issue #7266"), "{metadata}");
    assert_denied("cat terraform.tfstate.20260915-pre-490-rollout.backup");
    assert_denied("cp terraform.tfstate /tmp/x.txt");
    assert_denied("grep -c API_KEY .env");
    assert_denied("terraform apply -var-file=/repo/infra/terraform/local/terraform.tfvars");
    // #8093: a compound or wrapped copy gets no grant. The payload names a cwd
    // holding the source, and the bare copy there allows, so each deny is the
    // wrapper bound and not a missing-cwd or missing-file path.
    let copy_cwd = tempfile::tempdir().expect("tempdir");
    std::fs::write(copy_cwd.path().join("terraform.tfstate"), "{}").expect("state");
    for command in [
        "true; cp terraform.tfstate terraform.tfstate.old",
        "command cp terraform.tfstate terraform.tfstate.old",
    ] {
        let stdout = pm_guard_stdout_in(command, copy_cwd.path());
        assert!(stdout.contains("\"deny\""), "expected DENY: {command}");
    }
    let control = "cp terraform.tfstate terraform.tfstate.old";
    let stdout = pm_guard_stdout_in(control, copy_cwd.path());
    assert_eq!(stdout.trim(), "", "expected ALLOW, got: {stdout}");
    // #8093 critic HIGH: a path-qualified `cp` can be any binary of that name.
    // Each one exists, as `ln -s /bin/cat cp` leaves it, so the #8879 rule
    // judges a compiled program and lets it run; only the copy grant decides.
    #[cfg(unix)]
    {
        let tree = tempfile::tempdir().expect("tempdir");
        std::fs::write(tree.path().join("terraform.tfstate"), "{}").expect("state");
        for dir in ["", "bin/", "x/"] {
            std::fs::create_dir_all(tree.path().join(dir)).expect("dir");
            std::os::unix::fs::symlink("/bin/cat", tree.path().join(format!("{dir}cp")))
                .expect("cat named cp");
        }
        let absolute = format!("{}/x/cp", tree.path().display());
        for program in ["./cp", absolute.as_str(), "bin/cp"] {
            let command = format!("{program} terraform.tfstate terraform.tfstate.bak");
            let stdout = pm_guard_stdout_in(&command, tree.path());
            assert!(stdout.contains("\"deny\""), "expected DENY: {command}");
        }
        let control = "cp terraform.tfstate terraform.tfstate.bak";
        let stdout = pm_guard_stdout_in(control, tree.path());
        assert_eq!(stdout.trim(), "", "expected ALLOW, got: {stdout}");
    }
    // #7833: a body the shell prints or runs keeps its scan.
    assert_denied("cat <<'EOF'\nprint(open('.env').read())\nEOF");
    assert_denied("cat > /tmp/s.py <<'EOF' && python3 /tmp/s.py\nopen('.env')\nEOF");
    assert_denied("cat > /dev/stdout <<'EOF'\nprint(open('.env').read())\nEOF");
}

/// 🔴 REGRESSION (#8093 critic MEDIUM): the binary resolves a relative copy
/// destination against the payload's `cwd`, so a symlink standing there
/// keeps the deny while a new name keeps the grant.
#[cfg(unix)]
#[test]
fn pm_guard_denies_a_same_class_copy_through_a_symlink_8093() {
    let tree = tempfile::tempdir().expect("tempdir");
    let outside = tree.path().join("outside");
    std::fs::create_dir(&outside).expect("outside dir");
    std::os::unix::fs::symlink(&outside, tree.path().join("terraform.tfstate.link"))
        .expect("symlink");
    std::fs::write(tree.path().join("terraform.tfstate"), "{}").expect("source");
    let symlink = pm_guard_stdout_in("cp terraform.tfstate terraform.tfstate.link", tree.path());
    assert!(
        symlink.contains("\"deny\""),
        "expected DENY, got: {symlink}"
    );
    let fresh = pm_guard_stdout_in("cp terraform.tfstate terraform.tfstate.bak", tree.path());
    assert_eq!(fresh.trim(), "", "expected ALLOW, got: {fresh}");
}

/// The guard's stdout for a Bash `command` whose payload names `cwd` (#8093).
fn pm_guard_stdout_in(command: &str, cwd: &std::path::Path) -> String {
    let payload = serde_json::json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": { "command": command },
        "cwd": cwd,
    });
    let home = guard_home();
    run_pm_guard(&payload.to_string(), home.path())
}

/// 🔴 REGRESSION (#10974): a `--body` with Markdown code spans and bold
/// labels keeps the text-payload exemption; a live substitution still denies.
#[test]
fn pm_guard_keeps_the_body_exemption_with_code_spans_10974() {
    for command in [
        "gh issue comment 1 --body 'Notes: **Local:** copy `.env.local` per `tm doctor`'",
        "gh issue create --title 'x' --body 'Rotate `id_rsa` keys; **Secrets:** tokens'",
    ] {
        assert_allowed(command);
    }
    for command in [
        "gh issue comment 1 --body \"$(cat .env)\"",
        "gh issue comment 1 --body \"`cat .env`\"",
        "gh issue comment 1 --body '`x`' \"$(cat .env)\"",
        "gh issue comment 1 --body '`x`' --body-file .env",
    ] {
        assert_denied(command);
    }
}

/// #11262: redirect syntax glued to a word does not hide a script from the
/// rules, and a benign script under the same redirects is allowed.
#[test]
fn pm_guard_judges_a_script_behind_a_glued_redirect_11262() {
    let tree = tempfile::tempdir().expect("tempdir");
    std::fs::write(tree.path().join("r.py"), "print(open('.env').read())\n").expect("r.py");
    std::fs::write(tree.path().join("b.py"), "print('hello')\n").expect("b.py");
    for redirect in [
        ">out.txt",
        " 2>/dev/null",
        ">out.txt 2>&1",
        "&>out.txt",
        "<b.py",
    ] {
        let reader = format!("python3 r.py{redirect}");
        let denied = pm_guard_stdout_in(&reader, tree.path());
        assert!(
            denied.contains("\"deny\""),
            "`{reader}` must deny: {denied}"
        );
        let benign = format!("python3 b.py{redirect}");
        let allowed = pm_guard_stdout_in(&benign, tree.path());
        assert_eq!(allowed.trim(), "", "`{benign}` must allow: {allowed}");
    }
}

/// #12361: the reported command, judged by the WHOLE `tm hook --pm-guard`
/// dispatch (every rule, including the trust-anchor write rule), not by one
/// rule's unit test.
///
/// Why: a quoted-body `cat` heredoc to a variable destination was refused as a
/// secret-shaped source file. The unit test chains only some rules, so only
/// the built binary pins the primary acceptance criterion.
/// What: ALLOW the heredoc with `$S` assigned; DENY the same heredoc to
/// `$S/.env`, a plain `cat .env`, and (#12322) the heredoc with `$S` unassigned.
/// Test: itself; unit coverage in
/// `guard_12361_a_quoted_body_cat_to_a_variable_path_is_data`.
#[test]
fn pm_guard_allows_a_variable_dest_quoted_heredoc_whole_verdict_12361() {
    // #12361: the body's `[{k:r[k] ...}]` shape read as a secret source path.
    let body = "json.dump([{k:r[k] for k in r} for r in rows], f)";
    let (_dir, t) = scratch();
    assert_allowed(&format!("S={t}; cat > \"$S/x.py\" <<'EOF'\n{body}\nEOF"));
    assert_denied(&format!("cat > \"$S/.env\" <<'EOF'\n{body}\nEOF"));
    assert_denied("cat .env");
    // #12322 (ruling A): `$S` never assigned is a destination the guard cannot resolve.
    assert_denied(&format!("cat > \"$S/x.py\" <<'EOF'\n{body}\nEOF"));
}

/// #12361 C1: the same heredoc with `$S` assigned in the command first, judged
/// by the whole `tm hook --pm-guard` dispatch.
///
/// Why: the 2026-12-03 live check on tm 1.15.1 allowed the unassigned form
/// but refused `S=/tmp/x/` then the heredoc (GP-016).
/// What: ALLOW each assignment separator; DENY the `$S/.env` destination.
/// Test: itself; unit coverage in
/// `guard_12361_an_assigned_variable_dest_quoted_body_is_data`.
#[test]
fn pm_guard_allows_an_assigned_variable_dest_quoted_heredoc_12361() {
    let body =
        "json.dump([{k:r[k] for k in ('a','b')} for r in hit], open(S+'users_hits.json','w'))";
    let (_dir, t) = scratch();
    for prefix in [
        format!("S={t}/\n"),
        format!("S={t}; "),
        format!("S={t} && "),
        format!("export S={t}\n"),
    ] {
        assert_allowed(&format!("{prefix}cat > \"$S/x.py\" <<'EOF'\n{body}\nEOF"));
    }
    assert_denied(&format!("S={t}\ncat > \"$S/.env\" <<'EOF'\nX=1\nEOF"));
}

/// #12361 C1 critic round 3: a quoted literal value (`S="/tmp/x"`,
/// `S='/tmp/x'`) resolves as the unquoted value, judged by the whole
/// `tm hook --pm-guard` dispatch.
///
/// Why: the `json.dump([{k:r[k] …` body was refused after `S="/tmp/x"` while a
/// plain body was allowed, so the body changed the verdict.
/// What: ALLOW the `json.dump` body and a plain body after each quoted
/// spelling; DENY a `.env` or `id_rsa` name, and an unquoted body that reads a
/// key.
/// Test: itself; unit coverage in
/// `guard_12361_json_body_verdict_equals_plain_body_verdict`.
#[test]
fn pm_guard_allows_a_quoted_literal_dest_quoted_heredoc_12361() {
    let json = "import json\njson.dump([{k:r[k] for k in r} for r in rows], open(out, \"w\"))";
    let (_dir, t) = scratch();
    for prefix in [
        format!("S=\"{t}\"; "),
        format!("S='{t}'; "),
        format!("export S=\"{t}\"\n"),
    ] {
        for body in [json, "print('hello')"] {
            assert_allowed(&format!(
                "{prefix}cat > \"$S/scan.py\" <<'EOF'\n{body}\nEOF"
            ));
        }
    }
    for command in [
        format!("S=\"{t}\"; cat > \"$S/.env\" <<'EOF'\nprint('hello')\nEOF"),
        format!("S='{t}'; cat > \"$S/id_rsa\" <<'EOF'\nprint('hello')\nEOF"),
        format!("S=\"{t}\"; cat > \"$S/scan.py\" <<EOF\n$(cat ~/.ssh/id_rsa)\nEOF"),
    ] {
        assert_denied(&command);
    }
}

/// #12361 C1: the command the 2026-12-07 live check on tm 1.16.1 found
/// refused by GP-016, judged by the whole `tm hook --pm-guard` dispatch.
///
/// Why: `S=$(mktemp -d)` took no path through the assigned-variable grant, so
/// the copy rule read the `json.dump([{k:r[k] …` body as a secret source.
/// What: the payload's cwd is a fresh temp directory that is neither a git
/// checkout nor a linked worktree, stated so the GP-006 trust-anchor verdict,
/// which depends on the cwd, is not left to the runner. ALLOW the reported
/// command verbatim; DENY the same `mktemp` destination with a `.env` name.
/// Test: itself; the class table in
/// `guard_12361_a_quoted_body_never_changes_the_verdict_class`.
#[test]
fn pm_guard_allows_a_mktemp_dest_quoted_heredoc_12361() {
    let cwd = tempfile::tempdir().expect("tempdir");
    let reported = "S=$(mktemp -d); cat > \"$S/scan.py\" <<'EOF'\nimport json\njson.dump([{k:r[k] for k in r} for r in rows], open(out, \"w\"))\nEOF";
    let allowed = pm_guard_stdout_in(reported, cwd.path());
    assert_eq!(allowed.trim(), "", "must allow: {reported}\ngot: {allowed}");
    let secret = reported.replace("$S/scan.py", "$S/.env");
    let denied = pm_guard_stdout_in(&secret, cwd.path());
    assert!(
        denied.contains("\"deny\""),
        "must deny: {secret}\ngot: {denied}"
    );
}

/// #12361 phase 2 (Architect 13:51Z): the assigned-variable grant cannot be
/// turned toward a trust anchor or a secret-shaped file, judged by the whole
/// `tm hook --pm-guard` dispatch.
///
/// Why: the phase-1 grant applied to `S=/tmp/ok; S=<anchor>` and to a bare
/// `"$S"`, which the trust-anchor rule reads as a name in the working
/// directory, so the reported body reached an anchor unrefused.
/// What: DENY every indirection, reassignment, name-expansion, anchor-class
/// and secret-shaped row; the grant applies only to a temp-root destination.
/// Test: itself; unit coverage in
/// `guard_12361_an_assigned_variable_cannot_reach_an_anchor_or_secret`.
#[test]
fn pm_guard_refuses_an_assigned_variable_bypass_12361() {
    let body =
        "json.dump([{k:r[k] for k in ('a','b')} for r in hit], open(S+'users_hits.json','w'))";
    let h = |dest: &str| format!("cat > {dest} <<'EOF'\n{body}\nEOF");
    for command in [
        format!("S=/home/user/.claude\nT=$S\n{}", h("\"$T/settings.json\"")),
        format!("S=$HOME/.trusty-mpm\n{}", h("\"$S/config.toml\"")), // path-literal: allow (guard input)
        format!(
            "S=$(echo /home/user/.claude)\n{}",
            h("\"$S/settings.json\"")
        ),
        format!("S=`echo /home/user/.claude`\n{}", h("\"$S/settings.json\"")),
        format!(
            "S=/tmp/ok; S=/home/user/.claude/settings.json\n{}",
            h("\"$S\"")
        ),
        format!(
            "S=/tmp/ok; S=/home/user/.claude\n{}",
            h("\"$S/settings.json\"")
        ),
        format!("{}\nS=/home/user/.claude/settings.json", h("\"$S\"")),
        format!("(S=/home/user/.claude/settings.json)\n{}", h("\"$S\"")),
        format!(
            "true && S=/home/user/.claude/settings.json\n{}",
            h("\"$S\"")
        ),
        format!("S=/home/user/.claude\n{}", h("\"${S}/settings.json\"")),
        format!(
            "S=/tmp\n{}",
            h("\"${S:-/home/user/.claude}/settings.json\"")
        ),
        format!(
            "P=S; S=/home/user/.claude\n{}",
            h("\"${!P}/settings.json\"")
        ),
        format!("S=/home/user/.cl; X=aude\n{}", h("\"$S$X/settings.json\"")),
        format!(
            "S=/tmp/x\n{}",
            h("\"$S\"/../../home/user/.claude/settings.json")
        ),
        format!("S=~/.claude\n{}", h("\"$S/settings.json\"")),
        format!("S=/tmp/*/x\n{}", h("\"$S/settings.json\"")),
        format!("S=/home/user/.trusty-mpm\n{}", h("\"$S/config.toml\"")), // path-literal: allow (guard input)
        format!(
            "S=/home/user/.trusty-mpm/architect-launch\n{}",
            h("\"$S/r.json\"")
        ), // path-literal: allow (guard input)
        format!("S=/home/user/.trusty-mpm/config.toml\n{}", h("\"$S\"")), // path-literal: allow (guard input)
        format!("S=/home/user/.ssh\n{}", h("\"$S/authorized_keys\"")),
        format!("S=/tmp/x\n{}", h("\"$S/.env\"")),
        format!("S=/tmp/x\n{}", h("\"$S/id_rsa\"")),
        format!("S=/tmp/x\n{}", h("\"$S/server.pem\"")),
        format!("S=/tmp/x/.env\n{}", h("\"$S\"")),
        // #12361 rung-5 critic: fragments that join into `.env`.
        "S=/tmp/x/.en\nT=v\ncat > \"$S$T\" <<'EOF'\nX=1\nEOF".to_string(),
        format!("S=/tmp/x/.en\nT=v\n{}", h("\"$S$T\"")),
        format!("S=/tmp/x/.en\n{}", h("\"${S}v\"")),
    ] {
        assert_denied(&command);
    }
}

/// The deny reason of `command`, after [`assert_denied`] holds for it.
fn deny_reason(command: &str) -> String {
    assert_denied(command);
    let home = guard_home();
    let stdout = run_pm_guard(&bash_payload(command), home.path());
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).expect("deny JSON");
    parsed["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// 🔴 No new allow (#10567, df-D8r): the guard decodes no `$'…'` quote, so
/// every command that uses one is refused as unclassifiable (GP-004) — an
/// ordinary quote, one spelling a secret path, and one in a here-document.
#[test]
fn pm_guard_still_refuses_what_ansi_c_quoting_spells_10567() {
    for command in [
        r"echo $'a\tb'",
        r"cut -d $'\t' -f 2 Cargo.toml",
        r"cat $'\x2eenv'",
        r"echo $'a\tb' | tee .env.production",
        r"echo $'a\tb' > .env",
        "echo $'unterminated",
        r"echo $'a\nb'",
        "cat <<'E'\n$'a\\tb'\nE",
    ] {
        let reason = deny_reason(command);
        assert!(reason.contains("GP-004"), "{command}: {reason}");
    }
}

/// 🔴 REGRESSION (#10567 critic): a `$'` opened in a `#` comment is comment
/// text to bash, which reads the next line as code and `.\env` as `.env`.
/// Allowed at e01eddd83d, which decoded the comment into a quote.
#[test]
fn pm_guard_refuses_a_comment_opened_ansi_c_quote_reading_a_secret_10567() {
    let command = "true # $'\ncat .\\env # '";
    let reason = deny_reason(command);
    assert!(reason.contains("GP-004"), "{command}: {reason}");
}

/// 🔴 REGRESSION (#10567 critic): the same comment shape spells `git` as
/// `gi\t`, a destructive checkout in a main checkout. Allowed at e01eddd83d.
#[test]
fn pm_guard_refuses_a_comment_opened_ansi_c_quote_spelling_git_10567() {
    let main_checkout = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(main_checkout.path().join(".git")).expect(".git dir");
    for (command, policy) in [
        ("git checkout a1b2c3d -- .", "\"deny\""),
        ("true # $'\ngi\\t checkout a1b2c3d -- . # '", "GP-004"),
    ] {
        let stdout = pm_guard_stdout_in(command, main_checkout.path());
        assert!(
            stdout.contains("\"deny\"") && stdout.contains(policy),
            "expected DENY ({policy}) for {command}: {stdout}"
        );
    }
}

/// 🔴 REGRESSION (#12361): the three named false refusals, judged by the whole
/// `tm hook --pm-guard` dispatch, each beside the refusal that bounds it.
///
/// Test: itself; the class rows are in
/// `a_python_edit_with_an_escaped_quote_is_no_delete_12361`,
/// `a_printed_note_that_mentions_a_secret_name_is_no_copy_12361` and
/// `a_python_splat_is_no_glob_12361`.
#[test]
fn pm_guard_allows_the_named_false_refusals_12361() {
    let cwd = tempfile::tempdir().expect("tempdir");
    for (name, body) in [
        (
            "splat.py",
            "class L:\n    def __enter__(self):\n        return self\n    \
             def __exit__(self, *a):\n        return False\n",
        ),
        ("reads_env.py", "print(open(\".env\").read())\n"),
        (
            "glob_a.py",
            "import glob\nfor p in glob.glob(\"*a\"):\n    print(open(p).read())\n",
        ),
    ] {
        std::fs::write(cwd.path().join(name), body).expect("write script");
    }
    for command in [
        "python3 - <<'PY'\np='src/a.ts'\ns=open(p).read()\n\
         s=s.replace('api.delete(`/orgs/${org}/secrets/${name}`)', 'don\\'t')\n\
         open(p,'w').write(s)\nPY",
        "printf '%s\\n' 'note: rotate the credentials and check the .env handling' > /tmp/q-note.txt",
        "python3 splat.py",
    ] {
        let stdout = pm_guard_stdout_in(command, cwd.path());
        assert_eq!(stdout.trim(), "", "must allow: {command}\ngot: {stdout}");
    }
    for command in [
        "gh api -X DELETE repos/made-up-org/made-up-repo/actions/secrets/DEMO_NAME",
        "bash <<'EOF'\ngh api -X DELETE repos/made-up-org/made-up-repo/actions/secrets/DEMO_NAME\nEOF",
        // The Python text is run: by a pipe, or by `eval`.
        "python3 - <<'PY' | sh\ns = 'don\\'t'\nprint('$C$R -X DELETE repos/o/r/actions/secrets/X')\nPY",
        "eval \"$(python3 - <<'PY'\ns = 'don\\'t'\nprint('$C$R -X DELETE repos/o/r/actions/secrets/X')\nPY\n)\"",
        "cat /made-up-demo/app/.env > /tmp/q-copy.txt",
        "cp /made-up-demo/app/.env /tmp/q-copy.txt",
        "printf '%s\\n' \"$(cat /made-up-demo/app/.env)\" > /tmp/q-note.txt",
        "python3 reads_env.py",
        "python3 glob_a.py",
    ] {
        let stdout = pm_guard_stdout_in(command, cwd.path());
        assert!(
            stdout.contains("\"deny\""),
            "must deny: {command}\ngot: {stdout}"
        );
    }
}
