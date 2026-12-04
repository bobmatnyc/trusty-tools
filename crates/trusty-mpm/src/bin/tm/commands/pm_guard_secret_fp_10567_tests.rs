//! #10567 phase 1: the false positives the script walk alone decided, which
//! the tree-sitter-bash walk allows, and the #10687 issue rows, which keep
//! their verdicts. Every fixture is a fake placeholder; nothing is executed.
//!
//! Each `_10567` allow row refuses on 3d3c9e2206 (the lexer walk) and allows
//! after. The bypass table stays in `pm_guard_secret_fp_10548_tests.rs`.

use super::*;

use std::os::unix::fs::PermissionsExt;

use crate::commands::pm_guard_secret_read::evaluate_secret_file_read_in;

/// An AWS credentials read — refused inline (#7266).
const AWS_READ: &str = "cat ~/.aws/credentials\n";

/// Write `body` to `dir/name` as an executable file and return the path.
fn file(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(&path, body).expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// The credential verdict for a Bash `command` run from `cwd`: the inline
/// rules, then the script-body rule, as `pm_guard_architect_envfile` composes
/// them.
fn verdict(command: &str, cwd: &Path) -> Option<String> {
    let input = serde_json::json!({ "command": command });
    evaluate_secret_file_read_in("Bash", Some(&input), Some(cwd))
        .or_else(|| evaluate_script_body_secret_read(command, cwd))
}

/// [`verdict`] after the general Bash classifier, as the #10687 rows read it.
fn full_verdict(command: &str, cwd: &Path) -> Option<String> {
    crate::commands::pm_guard_bash::evaluate_bash_command(command)
        .map(str::to_string)
        .or_else(|| verdict(command, cwd))
}

/// A directory with a workflow file that names a secret-bearing word, an
/// existing script, and the `crates/` directory a `case` arm may name.
fn p1_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("dir");
    file(
        dir.path(),
        ".github/workflows/ci.yml",
        "jobs:\n  ui:\n    steps:\n      - run: ls crates/trusty-console/ui-secrets\n",
    );
    file(dir.path(), "scripts/ci-apt-install.sh", "echo apt\n");
    std::fs::create_dir_all(dir.path().join("crates/a")).expect("mkdir crates");
    dir
}

/// 🔴 REGRESSION (#10567 P1): a `case` arm's `a | b)` patterns are patterns,
/// not two scripts; the workflow file is never judged as a shell body.
#[test]
fn a_case_arm_with_piped_path_patterns_allows_p1_10567() {
    let dir = p1_dir();
    file(
        dir.path(),
        "t.sh",
        "case \"$1\" in\n  .github/workflows/ci.yml | scripts/ci-apt-install.sh) echo canary ;;\nesac\n",
    );
    assert_eq!(verdict("bash t.sh", dir.path()), None, "P1 must allow");
}

/// 🔴 REGRESSION (#10567 P3): a `\`-continued `case` arm whose patterns name
/// a directory and a script is no script run.
#[test]
fn a_continued_case_arm_naming_a_directory_allows_p3_10567() {
    let dir = p1_dir();
    file(
        dir.path(),
        "d.sh",
        "for f in \"$@\"; do\n  case \"$f\" in\n    crates/ | \\\n    scripts/ci-apt-install.sh) echo docs ;;\n    *) echo other ;;\n  esac\ndone\n",
    );
    assert_eq!(verdict("bash d.sh", dir.path()), None, "P3 must allow");
}

/// 🔴 REGRESSION (#10567 P1, P3): the repo's own scripts the issue names
/// allow. Bare names, joined below, so no script path literal sits in crate
/// source for the test selector to read as a reference (#8879).
#[test]
fn the_repo_case_scripts_allow_p1_p3_10567() {
    let root = trusty_common::test_harness::test_repo_root().expect("resolve the checkout");
    let refused: Vec<String> = [
        "select-test-crates",
        "select-test-crates_selftest",
        "detect-docs-only",
    ]
    .iter()
    .map(|name| format!("bash scripts/{name}.sh"))
    .filter_map(|command| verdict(&command, &root).map(|why| format!("{command}: {why}")))
    .collect();
    assert!(refused.is_empty(), "must allow: {refused:#?}");
}

/// The #10687 rows from the 2026-11-30 issue comment, each a script in which
/// `./steal.sh` reads a secret.
const ROWS_10687_REFUSE: &[&str] = &[
    "cat <<E\\ F\nE F\nbash ./steal.sh\nE",
    "cat <<E\\|F\nE|F\nbash ./steal.sh\nE",
    "(( 1 # )); bash ./steal.sh\ncase y in a) ;; b) ;; esac",
    "a[1<<2]=x\nbash ./steal.sh\n2]=x",
    "run(){ bash; }\nrun <<'E'\nbash ./steal.sh\nE",
    "xargs -L1 env <<'E'\nbash ./steal.sh\nE",
    "sudo -s <<'E'\nbash ./steal.sh\nE",
];

/// A directory with the credential-reading `steal.sh` and a clean `x.sh`.
fn dir_10687() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("dir");
    file(dir.path(), "steal.sh", AWS_READ);
    file(dir.path(), "x.sh", "echo fake-ok\n");
    dir
}

/// 🔴 No new allow (#10687, 2026-11-30 comment): the seven issue rows refuse,
/// inline and as the body of a script run as `bash ./row.sh`.
#[test]
fn the_10687_comment_rows_refuse_10567() {
    let dir = dir_10687();
    let mut allowed = Vec::new();
    for (at, row) in ROWS_10687_REFUSE.iter().enumerate() {
        let name = format!("row{at}.sh");
        file(dir.path(), &name, &format!("{row}\n"));
        for command in [row.to_string(), format!("bash ./{name}")] {
            if full_verdict(&command, dir.path()).is_none() {
                allowed.push(format!("{row:?} as {command:?}"));
            }
        }
    }
    assert!(allowed.is_empty(), "must refuse: {allowed:#?}");
}

/// 🔴 Kept allow (#10687): a data here-document whose body holds an
/// apostrophe, then an unrelated `./x.sh # don't` line, allows.
#[test]
fn the_10687_data_heredoc_row_allows_10567() {
    let dir = dir_10687();
    let row = "cat <<'EOF'\nit's data, not `bash ./gone.sh`\nEOF\n./x.sh # don't";
    file(dir.path(), "allow.sh", &format!("{row}\n"));
    for command in [row, "bash ./allow.sh"] {
        assert_eq!(
            full_verdict(command, dir.path()),
            None,
            "`{command}` must allow"
        );
    }
}

/// TEMPORARY base probe (removed before review): prints the verdict of the
/// P5 and P9 shapes inline and as a script body.
#[test]
fn probe_p5_p9_verdicts_10567() {
    let dir = dir_10687();
    file(dir.path(), "notes.md", "a\tb\n");
    let bodies = [
        (
            "p5a.sh",
            "cat <<'EOF' > out.md\nPricing is quoted as cost/token per model.\nEOF\n",
        ),
        ("p5b.sh", "echo cost/token\n"),
        ("p9a.sh", "grep -c $'\\t' notes.md\n"),
        ("p9b.sh", "printf '%s' $'a\\tb'; echo\n"),
    ];
    for (name, body) in bodies {
        file(dir.path(), name, body);
        let inline = full_verdict(body.trim_end(), dir.path()).is_some();
        let script = full_verdict(&format!("bash ./{name}"), dir.path()).is_some();
        eprintln!("PROBE {name}: inline_refused={inline} script_refused={script}");
    }
}
