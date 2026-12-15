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

/// 🔴 REGRESSION (#10567 P3): the repo's docs-only detector allows. A bare
/// name, joined below, so no script path literal sits in crate source for the
/// test selector to read as a reference (#8879). `select-test-crates.sh`
/// stays refused: it runs `bash "$relevance"`, a computed script path.
#[test]
fn the_repo_docs_only_script_allows_p3_10567() {
    let root = trusty_common::test_harness::test_repo_root().expect("resolve the checkout");
    let command = format!("bash scripts/{}.sh", "detect-docs-only");
    assert_eq!(verdict(&command, &root), None, "`{command}` must allow");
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

/// #12418: a trailing comment holding `;` and a script word; `./gone.sh` does
/// not exist, so a guard that reads the comment as code refuses it.
const ROWS_12418_ALLOW: &[&str] = &[
    "echo hi # it's; ./gone.sh",
    "echo hi # its; ./gone.sh",
    "true # don't; bash ./gone.sh",
];

/// 🔴 REGRESSION (#12418): the text after `;` inside a comment runs nothing,
/// inline and as the body of a script run as `bash ./fp.sh`. The body form
/// refused on 1.15.1, whose script walk cut the body with the lexer.
#[test]
fn a_semicolon_inside_a_trailing_comment_runs_nothing_12418() {
    let dir = dir_10687();
    let mut refused = Vec::new();
    for row in ROWS_12418_ALLOW {
        file(dir.path(), "fp.sh", &format!("{row}\n"));
        for command in [row.to_string(), "bash ./fp.sh".to_string()] {
            if let Some(why) = full_verdict(&command, dir.path()) {
                refused.push(format!("{row:?} as {command:?}: {why}"));
            }
        }
    }
    assert!(refused.is_empty(), "must allow: {refused:#?}");
}

/// #12418 near misses: each `./gone.sh` is a real command, not comment text.
const ROWS_12418_REFUSE: &[&str] = &[
    // A `;` outside any comment.
    "echo hi; ./gone.sh",
    // A newline ends the comment.
    "echo hi # it's\n./gone.sh",
    // `#` inside quotes starts no comment.
    "echo \"hi # it's\"; ./gone.sh",
    "echo 'hi # x'; ./gone.sh",
    // `#` not preceded by whitespace is part of the word.
    "echo hi#x; ./gone.sh",
    // `#` inside a here-string's word.
    "cat <<< '# x'; ./gone.sh",
    "cat <<< x#y; ./gone.sh",
];

/// 🔴 No new allow (#12418): every near miss still refuses, inline and as a
/// script body, both when the command is a missing script and when it is a
/// script that reads a credential.
#[test]
fn near_misses_of_a_comment_semicolon_still_refuse_12418() {
    let dir = dir_10687();
    let mut allowed = Vec::new();
    for (at, base) in ROWS_12418_REFUSE.iter().enumerate() {
        for run in ["./gone.sh", "bash ./steal.sh"] {
            let row = base.replace("./gone.sh", run);
            let name = format!("near{at}.sh");
            file(dir.path(), &name, &format!("{row}\n"));
            for command in [row.clone(), format!("bash ./{name}")] {
                if full_verdict(&command, dir.path()).is_none() {
                    allowed.push(format!("{row:?} as {command:?}"));
                }
            }
        }
    }
    assert!(allowed.is_empty(), "must refuse: {allowed:#?}");
}

/// #10567 P4: a comment line that ends in `\`, then another comment line, as
/// the usage block of `scripts/package_content.sh` is written.
const P4_COMMENT: &str = "#   run --version 0.1.0 --out-dir dist \\\n#     [--source-root DIR]\n";

/// 🔴 REGRESSION (#10567 P4): a `\` at the end of a comment continues
/// nothing, so the comment line after it is a comment. The fixture script and
/// the repo's own `package_content.sh` allow.
#[test]
fn a_backslash_ending_a_comment_allows_p4_10567() {
    let dir = dir_10687();
    let body = format!("{P4_COMMENT}echo fake-ok\n");
    file(dir.path(), "p4.sh", &body);
    for command in [body.as_str(), "bash ./p4.sh"] {
        assert_eq!(verdict(command, dir.path()), None, "`{command}` must allow");
    }
    let root = trusty_common::test_harness::test_repo_root().expect("resolve the checkout");
    let command = format!(
        "bash scripts/{}.sh --version 0.1.0 --out-dir dist",
        "package_content"
    );
    assert_eq!(verdict(&command, &root), None, "`{command}` must allow");
}

/// #10567 P4 near misses: a credential read after the comment block, and a
/// `\` outside any comment (after a comment line, after a quoted `#`), which
/// bash joins to `#;bash ./steal.sh`, so `./steal.sh` runs.
const ROWS_P4_REFUSE: &[&str] = &[
    "#   run --out-dir dist \\\n#     [--source-root DIR]\ncat ~/.aws/credentials\n",
    "echo hi # c \\\ntrue\\\n#;bash ./steal.sh\n",
    "echo '# x'\\\n#;bash ./steal.sh\n",
];

/// 🔴 No new allow (#10567 P4): each near miss refuses, inline and as the
/// body of a script run as `bash ./p4n<N>.sh`.
#[test]
fn a_backslash_comment_near_miss_still_refuses_p4_10567() {
    let dir = dir_10687();
    let mut allowed = Vec::new();
    for (at, row) in ROWS_P4_REFUSE.iter().enumerate() {
        let name = format!("p4n{at}.sh");
        file(dir.path(), &name, row);
        for command in [row.to_string(), format!("bash ./{name}")] {
            if full_verdict(&command, dir.path()).is_none() {
                allowed.push(format!("{row:?} as {command:?}"));
            }
        }
    }
    assert!(allowed.is_empty(), "must refuse: {allowed:#?}");
}
