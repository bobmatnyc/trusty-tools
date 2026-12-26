//! Tests for the #13814 shared-temp wildcard delete rule
//! (`shared_temp_wildcard.rs`).

use std::path::Path;

use super::*;

/// A macOS-shaped environment: `$TMPDIR` under `/var/folders`.
fn env() -> PathEnv {
    PathEnv {
        tmpdir: Some("/var/folders/xy/abc123/T/".into()),
        tmp: None,
        home: Some("/Users/me".into()),
    }
}

fn verdict(command: &str) -> Option<String> {
    shared_temp_wildcard_refusal_in(command, Path::new("/Users/me/repo"), &env())
}

/// 🔴 REGRESSION (#13814): the two observed forms are refused, and the
/// refusal names the `mktemp -d` form.
#[test]
fn refuses_the_observed_wildcard_deletes_13814() {
    for command in ["rm -f /tmp/abc-*", "rm -rf /var/folders/*/*/T/tmp.*"] {
        let reason = verdict(command).unwrap_or_else(|| panic!("`{command}` must be refused"));
        assert!(reason.contains(command), "{reason}");
        assert!(reason.contains("d=$(mktemp -d)"), "{reason}");
        assert!(reason.contains("rm -rf \"$d\""), "{reason}");
    }
}

/// #13814: other flag spellings, `$TMPDIR`, a `cd` into a temp root, a
/// chained command and a wrapper reach the same refusal.
#[test]
fn refuses_other_spellings_of_the_same_delete_13814() {
    for command in [
        "rm -fr /tmp/abc-*",
        "rm --force /tmp/abc-?",
        "rm -- /tmp/[ab]*",
        "rm -rf /tmp/*",
        "rm -rf $TMPDIR/tmp.*",
        "rm -rf /var/folders/xy/abc123/T/tmp.*",
        "cd /tmp && rm -f abc-*",
        "true; rm -f /tmp/abc-*",
        "sudo rm -f /tmp/abc-*",
        "rm -f /tmp/keep /tmp/abc-*",
    ] {
        assert!(verdict(command).is_some(), "`{command}` must be refused");
    }
}

/// #13814: a concrete temp path, a mktemp directory, a glob inside one's own
/// temp directory and a wildcard outside the shared temp roots stay allowed.
#[test]
fn allows_concrete_and_non_temp_deletes_13814() {
    for command in [
        "rm -rf \"$d\"",
        "rm -rf /tmp/tmp.AbC123",
        "rm -f /tmp/known-file",
        "rm -rf /tmp/tmp.AbC123/*",
        "rm -f build/*.o",
        "rm -rf /Users/me/repo/target/tmp.*",
        "echo rm -f /tmp/abc-*",
        "ls /tmp/abc-*",
        "rm -f /var/folders/xy/abc123/T/tmp.AbC/*",
    ] {
        assert_eq!(verdict(command), None, "`{command}` must be allowed");
    }
}

/// #13814 residual: `/private/tmp` (macOS's real path of `/tmp`) is not one of
/// the two built forms.
#[test]
fn private_tmp_is_not_a_built_form_13814() {
    assert_eq!(verdict("rm -f /private/tmp/abc-*"), None);
}

/// #14108: this rule reads no body, so a `cd` in one that may never run does
/// not move the delete out of the temp root. 2.0.0 refuses each row.
#[test]
fn a_cd_in_a_body_lifts_no_refusal_14108() {
    for command in [
        "repeat 0 { cd /wt }; rm -rf *",
        "f() { cd /wt }; rm -rf *",
        "trap 'cd /wt' EXIT; rm -rf *",
        "if false; then cd /wt; fi; rm -rf *",
    ] {
        let refused = shared_temp_wildcard_refusal_in(command, Path::new("/tmp"), &env());
        assert!(refused.is_some(), "`{command}` must be refused");
    }
}
