//! Tests for `tm channels routes list|add|remove` (#10119).
//!
//! Why: a route change must need the owner's approval through a PR and must
//! be logged. Each test goes red if the CLI writes a route on the default
//! branch, writes an unlogged change, writes an invalid file, or lets a
//! branch edit take effect before it merges.
//! What: a temp home with a host ceiling, a temp git repo per project, and
//! the real loader. No daemon, no network.
//! Test: this is the test module.

use std::path::{Path, PathBuf};

use trusty_channels::policy::{Channel, GateError, MessageKind};

use super::audit_log::audit_path;
use super::route_edit::{self, RouteAdd, RouteEditError};

const BOB: &str = "U0ABCDEF1";
const EVE: &str = "U0ABCDEF2";
const WHO: &str = "tester";
const ROUTES: &str = ".trusty-channels/routes.toml";

/// A canonical temp home (macOS tempdirs sit under a symlink).
struct Home {
    _tmp: tempfile::TempDir,
    home: PathBuf,
}

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = std::fs::canonicalize(tmp.path()).expect("canonical");
        Self { _tmp: tmp, home }
    }

    /// A host ceiling enabling Slack for `dir`.
    fn write_host(&self, dir: &Path) {
        let path = trusty_common::crate_config::crate_config_path_at(
            &crate::core::config_base::config_base_under(&self.home),
            "trusty-mpm",
        );
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let yaml = format!(
            "channels:\n  version: 1\n  slack:\n    enabled: true\n    connection: {{ bot_ref: \
             slack, app_ref: slack-app }}\n    projects: [\"{}\"]\n",
            dir.display()
        );
        std::fs::write(path, yaml).expect("write host");
    }

    fn audit(&self) -> String {
        std::fs::read_to_string(audit_path(&self.home)).unwrap_or_default()
    }
}

/// Run git in `dir` with every `GIT_*` variable cleared and a fixed identity.
fn git(dir: &Path, args: &[&str]) {
    let mut cmd = trusty_common::git::command();
    cmd.current_dir(dir).args([
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
    ]);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd.args(args).output().expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A repo on `main` with bob's Slack route committed, listed by the host.
fn project(home: &Home) -> PathBuf {
    let dir = home.home.join("proj");
    std::fs::create_dir(&dir).expect("mkdir");
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(dir.join(".trusty-channels")).expect("mkdir");
    let text = format!(
        "version = 2\n\n# reviewed\n[[slack.routes]]\nname = \"bob-dm\"\nrecipient = \"{BOB}\"\n\
         kinds = [\"question\"]\n"
    );
    std::fs::write(dir.join(ROUTES), text).expect("write");
    git(&dir, &["add", ROUTES]);
    git(&dir, &["commit", "-q", "-m", "routes"]);
    home.write_host(&dir);
    dir
}

fn eve(dir: &Path) -> RouteAdd {
    RouteAdd {
        project: dir.to_path_buf(),
        channel: Channel::Slack,
        name: "eve-dm".into(),
        recipient: EVE.into(),
        kinds: vec![MessageKind::Question],
    }
}

fn routes_text(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(ROUTES)).expect("read routes")
}

/// The names of the routes in effect.
fn effective(home: &Home) -> Vec<String> {
    let report = route_edit::list(Some(home.home.clone()));
    report
        .policy
        .routes()
        .iter()
        .map(|r| r.name().to_string())
        .collect()
}

#[test]
fn routes_list_prints_the_routing_table_10119() {
    let home = Home::new();
    let dir = project(&home);
    let report = route_edit::list(Some(home.home.clone()));
    assert_eq!(effective(&home), vec!["bob-dm".to_string()]);
    let text = route_edit::render(&report);
    assert!(text.contains("bob-dm"), "{text}");
    assert!(text.contains(BOB), "{text}");
    assert!(text.contains("slack"), "{text}");
    assert!(text.contains("question"), "{text}");
    assert!(text.contains(&dir.display().to_string()), "{text}");
}

#[test]
fn routes_add_on_default_branch_is_refused_without_approval_10119() {
    let home = Home::new();
    let dir = project(&home);
    let before = routes_text(&dir);
    let err = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect_err("refused");
    assert!(
        matches!(&err, RouteEditError::OnDefaultBranch { default } if default == "main"),
        "{err:?}"
    );
    assert!(err.to_string().contains("PR"), "{err}");
    assert_eq!(routes_text(&dir), before, "the file must not change");
    assert_eq!(home.audit(), "", "a refused change writes no record");
    let err = route_edit::remove(Some(&home.home), WHO, &dir, Channel::Slack, "bob-dm")
        .expect_err("remove refused too");
    assert!(
        matches!(err, RouteEditError::OnDefaultBranch { .. }),
        "{err:?}"
    );
    assert_eq!(routes_text(&dir), before);
    assert_eq!(effective(&home), vec!["bob-dm".to_string()]);
}

#[test]
fn routes_add_on_branch_writes_logs_and_stays_out_of_effect_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "route-eve"]);
    let change = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect("added");
    assert_eq!(change.branch, "route-eve");
    assert_eq!(change.default_branch, "main");
    assert_eq!(change.routes, 2);
    let text = routes_text(&dir);
    assert!(text.contains("# reviewed"), "comments kept: {text}");
    assert!(text.contains("eve-dm") && text.contains(EVE), "{text}");
    let audit = home.audit();
    assert_eq!(audit.lines().count(), 1, "{audit}");
    assert!(audit.contains("route_changed"), "{audit}");
    assert!(audit.contains("cli_route_add"), "{audit}");
    assert!(audit.contains("eve-dm"), "{audit}");
    assert!(audit.contains(WHO), "{audit}");
    assert!(audit.contains("\"ts\""), "{audit}");
    // #10119: unapproved, the edit has no effect on live routing. Checked
    // from the default branch, where the loader does read the file (bob-dm
    // is in effect), so eve-dm being absent is not the loader withholding
    // the whole file while HEAD is on the route branch.
    git(&dir, &["add", ROUTES]);
    git(&dir, &["commit", "-q", "-m", "add eve"]);
    git(&dir, &["checkout", "-q", "main"]);
    assert_eq!(effective(&home), vec!["bob-dm".to_string()]);
    // Approved: merged to the default branch, it takes effect.
    git(&dir, &["merge", "-q", "--ff-only", "route-eve"]);
    assert_eq!(
        effective(&home),
        vec!["bob-dm".to_string(), "eve-dm".to_string()]
    );
}

#[test]
fn routes_remove_on_branch_writes_and_logs_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "drop-bob"]);
    let change =
        route_edit::remove(Some(&home.home), WHO, &dir, Channel::Slack, "bob-dm").expect("removed");
    assert_eq!(change.routes, 0);
    let text = routes_text(&dir);
    assert!(!text.contains("bob-dm"), "{text}");
    assert!(
        trusty_channels::policy::parse_project_file(&text, Some(&home.home)).is_ok(),
        "{text}"
    );
    let audit = home.audit();
    assert!(audit.contains("cli_route_remove"), "{audit}");
    assert!(audit.contains("bob-dm"), "{audit}");
}

#[test]
fn routes_remove_unknown_name_is_refused_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "drop"]);
    let before = routes_text(&dir);
    let err = route_edit::remove(Some(&home.home), WHO, &dir, Channel::Slack, "nobody")
        .expect_err("refused");
    assert!(matches!(err, RouteEditError::NotFound { .. }), "{err:?}");
    assert_eq!(routes_text(&dir), before);
    assert_eq!(home.audit(), "");
}

#[test]
fn routes_add_invalid_route_is_refused_unwritten_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "bad"]);
    let before = routes_text(&dir);
    // A channel id, not a user id.
    let mut bad = eve(&dir);
    bad.recipient = "C0CHANNEL".into();
    let err = route_edit::add(Some(&home.home), WHO, &bad).expect_err("invalid");
    assert!(matches!(err, RouteEditError::Invalid(_)), "{err:?}");
    // A second route to bob overlaps the first.
    let mut dup = eve(&dir);
    dup.recipient = BOB.into();
    let err = route_edit::add(Some(&home.home), WHO, &dup).expect_err("overlap");
    assert!(matches!(err, RouteEditError::Invalid(_)), "{err:?}");
    assert_eq!(routes_text(&dir), before);
    assert_eq!(home.audit(), "");
}

#[test]
fn routes_add_unlogged_change_is_not_written_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "eve"]);
    let before = routes_text(&dir);
    // A regular file where the log's directory must go: the append fails.
    let log_dir = audit_path(&home.home)
        .parent()
        .expect("log dir")
        .to_path_buf();
    std::fs::write(&log_dir, "not a dir").expect("block log dir");
    let err = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect_err("unlogged");
    assert!(matches!(err, RouteEditError::Audit(_)), "{err:?}");
    assert_eq!(
        routes_text(&dir),
        before,
        "an unlogged change is not written"
    );
}

#[test]
fn routes_add_without_home_is_refused_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "eve"]);
    let before = routes_text(&dir);
    let err = route_edit::add(None, WHO, &eve(&dir)).expect_err("no home");
    assert!(matches!(err, RouteEditError::NoHome), "{err:?}");
    assert_eq!(routes_text(&dir), before);
}

#[test]
fn routes_add_through_symlinked_dir_is_refused_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "eve"]);
    let elsewhere = home.home.join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("mkdir");
    std::fs::rename(dir.join(".trusty-channels"), elsewhere.join("tc")).expect("move");
    std::os::unix::fs::symlink(elsewhere.join("tc"), dir.join(".trusty-channels"))
        .expect("symlink");
    let target = elsewhere.join("tc/routes.toml");
    let before = std::fs::read_to_string(&target).expect("read");
    let err = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect_err("symlink");
    assert!(matches!(err, RouteEditError::NotRegular { .. }), "{err:?}");
    assert_eq!(std::fs::read_to_string(&target).expect("read"), before);
}

#[test]
fn routes_add_creates_a_missing_file_on_branch_10119() {
    let home = Home::new();
    let dir = home.home.join("fresh");
    std::fs::create_dir(&dir).expect("mkdir");
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "root"]);
    git(&dir, &["checkout", "-q", "-b", "first"]);
    let change = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect("added");
    assert_eq!(change.routes, 1);
    let text = routes_text(&dir);
    let file =
        trusty_channels::policy::parse_project_file(&text, Some(&home.home)).expect("valid file");
    assert_eq!(file.version, 2);
    assert_eq!(file.routes.len(), 1);
}

#[test]
fn routes_add_on_detached_head_is_refused_unwritten_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "--detach"]);
    let before = std::fs::read(dir.join(ROUTES)).expect("read");
    let err = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect_err("detached");
    assert!(
        matches!(err, RouteEditError::Gate(GateError::DetachedHead)),
        "{err:?}"
    );
    assert_eq!(std::fs::read(dir.join(ROUTES)).expect("read"), before);
    assert_eq!(home.audit(), "", "a refused change writes no record");
}

#[test]
fn routes_add_outside_a_git_repo_is_refused_uncreated_10119() {
    let home = Home::new();
    let dir = home.home.join("plain");
    std::fs::create_dir(&dir).expect("mkdir");
    let err = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect_err("not a repo");
    assert!(
        matches!(err, RouteEditError::Gate(GateError::NotARepository)),
        "{err:?}"
    );
    assert!(!dir.join(".trusty-channels").exists(), "nothing created");
    assert_eq!(home.audit(), "", "a refused change writes no record");
}

#[test]
fn routes_add_to_unparseable_file_is_refused_unchanged_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "eve"]);
    let corrupt = b"version = 2\n[[slack.routes\nname = \"bob-dm\"\n".to_vec();
    std::fs::write(dir.join(ROUTES), &corrupt).expect("corrupt");
    let err = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect_err("corrupt");
    assert!(matches!(err, RouteEditError::Invalid(_)), "{err:?}");
    assert_eq!(std::fs::read(dir.join(ROUTES)).expect("read"), corrupt);
    assert_eq!(home.audit(), "", "a refused change writes no record");
}

#[test]
fn routes_add_through_symlinked_file_is_refused_10119() {
    let home = Home::new();
    let dir = project(&home);
    git(&dir, &["checkout", "-q", "-b", "eve"]);
    let target = home.home.join("elsewhere.toml");
    std::fs::rename(dir.join(ROUTES), &target).expect("move");
    std::os::unix::fs::symlink(&target, dir.join(ROUTES)).expect("symlink");
    let before = std::fs::read(&target).expect("read");
    let err = route_edit::add(Some(&home.home), WHO, &eve(&dir)).expect_err("symlink");
    assert!(
        matches!(
            err,
            RouteEditError::NotRegular {
                what: "routes.toml",
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&target).expect("read"), before);
    let link = std::fs::symlink_metadata(dir.join(ROUTES)).expect("lstat");
    assert!(link.file_type().is_symlink(), "the link is not replaced");
    assert_eq!(home.audit(), "", "a refused change writes no record");
}
