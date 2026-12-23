//! Tests for the #12107 daemon-start gh shim refresh. Every shim lives in a
//! temp state root; no test runs gh, reads a keyring or sends a request.

use std::path::{Path, PathBuf};

use super::{parse_shim, refresh_gh_shims};
use crate::core::gh_login_verify::VerifiedLogin;
use crate::core::gh_session_shim::{SHIM_TOKEN_BOUND_SECS, shim_dir, shim_root, shim_script};

/// A shim as tm 1.14.x wrote it before #11233 and #11803, copied from an
/// installed shim with `@LOGIN@`, `@HOST@`, `@DIR@` and `@REAL@` for its values.
const PRE_11803_SHIM: &str = r#"#!/bin/sh
# trusty-mpm gh credential shim (#9750) for gh account '@LOGIN@' on @HOST@.
# It holds no token: each gh call asks gh for that account's token and
# hands it to this one gh process only.
real='@REAL@'
token=$(
  env -u GH_TOKEN -u GITHUB_TOKEN -u GH_ENTERPRISE_TOKEN -u GITHUB_ENTERPRISE_TOKEN GH_CONFIG_DIR='@DIR@' "$real" auth token --hostname '@HOST@' --user '@LOGIN@' &
  pid=$!
  (sleep 5; kill "$pid") >/dev/null 2>&1 &
  watchdog=$!
  wait "$pid"
  status=$?
  kill "$watchdog" 2>/dev/null
  exit "$status"
)
if [ $? -ne 0 ] || [ -z "$token" ]; then
  echo "tm: gh account '@LOGIN@' has no token gh can read on @HOST@ (logged out, keychain locked, or gh did not answer within 5s). Run: gh auth login --hostname @HOST@ (as @LOGIN@) or gh auth refresh -h @HOST@ -u @LOGIN@." >&2
  exit 1
fi
unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN
GH_TOKEN="$token"
export GH_TOKEN
unset token
[ -t 1 ] && exec "$real" "$@"
if [ "$status" -eq 1 ] && grep -Eq 'API rate limit (already )?exceeded' "$out/2"; then
  echo "tm: GitHub refused this gh call on its primary GraphQL rate limit (gh account '@LOGIN@' on @HOST@); $when. tm did not retry it." >&2
  exit 1
fi
exit "$status"
"#;

/// `login` verified on github.com under `config_dir`.
fn verified(login: &str, config_dir: &Path) -> VerifiedLogin {
    VerifiedLogin {
        login: login.into(),
        host: "github.com".into(),
        config_dir: config_dir.to_path_buf(),
    }
}

/// The pre-#11803 text for `v` running `real`.
fn old_text(v: &VerifiedLogin, real: &Path) -> String {
    PRE_11803_SHIM
        .replace("@LOGIN@", &v.login)
        .replace("@HOST@", &v.host)
        .replace("@DIR@", &v.config_dir.display().to_string())
        .replace("@REAL@", &real.display().to_string())
}

/// Plant `text` as `v`'s shim under `state_root`, 0755 in a 0700 dir, and
/// return the shim file.
fn plant(state_root: &Path, v: &VerifiedLogin, text: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = shim_dir(state_root, v);
    std::fs::create_dir_all(&dir).expect("shim dir");
    for d in [shim_root(state_root), dir.clone()] {
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).expect("chmod dir");
    }
    let gh = dir.join("gh");
    std::fs::write(&gh, text).expect("plant shim");
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).expect("chmod shim");
    gh
}

/// The current template for `v` running `real` under `state_root`.
fn current(state_root: &Path, v: &VerifiedLogin, real: &Path) -> String {
    shim_script(v, real, &shim_root(state_root), SHIM_TOKEN_BOUND_SECS).expect("renders")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read shim")
}

#[test]
fn parse_shim_reads_back_what_shim_script_wrote() {
    let v = verified("octo-cat.1", Path::new("/x/gh-accounts/octo"));
    let real = Path::new("/opt/homebrew/bin/gh");
    for text in [current(Path::new("/x"), &v, real), old_text(&v, real)] {
        let parsed = parse_shim(&text).expect("parses");
        assert_eq!(parsed.verified, v);
        assert_eq!(parsed.real_gh, real);
    }
}

#[test]
fn a_pre_11803_shim_is_rerendered_to_the_current_template() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().expect("tempdir");
    let v = verified("octo", &tmp.path().join("gh-accounts/octo"));
    let real = Path::new("/opt/homebrew/bin/gh");
    let gh = plant(tmp.path(), &v, &old_text(&v, real));

    let report = refresh_gh_shims(tmp.path());

    assert_eq!(
        read(&gh),
        current(tmp.path(), &v, real),
        "the shim holds the current template"
    );
    assert!(
        read(&gh).contains(crate::core::gh_session_shim::RATE_LIMIT_UNKNOWN_KIND_MARKER),
        "the #11803 line reached the shim"
    );
    assert_eq!(
        report.refreshed,
        vec![gh.parent().expect("dir").to_path_buf()]
    );
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let mode = |p: &Path| p.metadata().expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode(&gh), 0o755);
    assert_eq!(mode(gh.parent().expect("dir")), 0o700);
    let strays: Vec<_> = std::fs::read_dir(gh.parent().expect("dir"))
        .expect("list")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(
        strays,
        vec![std::ffi::OsString::from("gh")],
        "no temp file is left"
    );
}

#[test]
fn a_second_refresh_leaves_content_and_mtime_unchanged() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let v = verified("octo", &tmp.path().join("gh-accounts/octo"));
    let real = Path::new("/opt/homebrew/bin/gh");
    let gh = plant(tmp.path(), &v, &old_text(&v, real));
    refresh_gh_shims(tmp.path());
    let (text, mtime) = (
        read(&gh),
        gh.metadata().expect("meta").modified().expect("mtime"),
    );

    std::thread::sleep(std::time::Duration::from_millis(20));
    let report = refresh_gh_shims(tmp.path());

    assert_eq!(read(&gh), text);
    assert_eq!(
        gh.metadata().expect("meta").modified().expect("mtime"),
        mtime
    );
    assert!(report.refreshed.is_empty());
    assert_eq!(report.current.len(), 1);
}

#[test]
fn an_unparseable_shim_is_kept_byte_for_byte_and_the_rest_refresh() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let real = Path::new("/opt/homebrew/bin/gh");
    let bad_v = verified("aaa-broken", &tmp.path().join("gh-accounts/a"));
    let bad_text = "#!/bin/sh\n# hand-edited, not a tm shim\nexec /usr/bin/gh \"$@\"\n";
    let bad = plant(tmp.path(), &bad_v, bad_text);
    let good_v = verified("zzz-good", &tmp.path().join("gh-accounts/z"));
    let good = plant(tmp.path(), &good_v, &old_text(&good_v, real));

    let report = refresh_gh_shims(tmp.path());

    assert_eq!(read(&bad), bad_text, "the unparseable shim is untouched");
    assert_eq!(
        read(&good),
        current(tmp.path(), &good_v, real),
        "the next shim still refreshed"
    );
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, bad.parent().expect("dir"));
    assert!(
        report.failed[0].1.contains("cannot parse"),
        "{}",
        report.failed[0].1
    );
}

#[test]
fn a_failed_write_keeps_the_original_and_the_rest_refresh() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let real = Path::new("/opt/homebrew/bin/gh");
    let stuck_v = verified("aaa-stuck", &tmp.path().join("gh-accounts/a"));
    let stuck_text = old_text(&stuck_v, real);
    let stuck = plant(tmp.path(), &stuck_v, &stuck_text);
    // A directory where the temp file must go makes the write itself fail.
    let temp = stuck
        .parent()
        .expect("dir")
        .join(format!(".gh.{}.tmp", std::process::id()));
    std::fs::create_dir(&temp).expect("block the temp path");
    let good_v = verified("zzz-good", &tmp.path().join("gh-accounts/z"));
    let good = plant(tmp.path(), &good_v, &old_text(&good_v, real));

    let report = refresh_gh_shims(tmp.path());

    assert_eq!(read(&stuck), stuck_text, "the original shim is intact");
    assert_eq!(read(&good), current(tmp.path(), &good_v, real));
    assert_eq!(
        report.refreshed,
        vec![good.parent().expect("dir").to_path_buf()]
    );
    assert_eq!(
        report.failed.len(),
        1,
        "the failure is reported, not swallowed"
    );
    assert!(
        report.failed[0].1.contains("cannot write"),
        "{}",
        report.failed[0].1
    );
}

#[test]
fn a_shim_whose_dir_name_disagrees_is_kept() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let real = Path::new("/opt/homebrew/bin/gh");
    let named = verified("octo", &tmp.path().join("gh-accounts/one"));
    let inside = verified("octo", &tmp.path().join("gh-accounts/other"));
    let text = old_text(&inside, real);
    let gh = plant(tmp.path(), &named, &text);

    let report = refresh_gh_shims(tmp.path());

    assert_eq!(read(&gh), text);
    assert!(
        !shim_dir(tmp.path(), &inside).exists(),
        "no shim is written elsewhere"
    );
    assert_eq!(report.failed.len(), 1);
    assert!(
        report.failed[0].1.contains("dir name"),
        "{}",
        report.failed[0].1
    );
}

#[test]
fn a_missing_shim_root_is_an_empty_report() {
    let tmp = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        refresh_gh_shims(tmp.path()),
        super::ShimRefreshReport::default()
    );
}
