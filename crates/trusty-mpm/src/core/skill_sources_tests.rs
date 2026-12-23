//! Tests for git skill sources (#10184): config, validation, sync, ownership.
//!
//! Every test runs offline: a [`FakeSource`] git backend copies a fixture
//! tree, and `sync_via_a_local_bare_repo` uses a `file://` bare repo.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use tempfile::TempDir;

use super::*;
use crate::core::skill_manifest::SkillManifest;
use crate::core::skill_sources_sync::{discover_skills, source_git_backend, sync_sources};
use crate::provisioner::workspace::{GitBackend, ProvisionError};

/// Offline git backend: `clone_repo`/`fetch_and_reset` copy a fixture tree.
#[derive(Default)]
struct FakeSource {
    trees: HashMap<String, PathBuf>,
    fail: bool,
    calls: Mutex<Vec<String>>,
}

impl FakeSource {
    fn with(url: &str, tree: &Path) -> Self {
        let mut fake = Self::default();
        fake.trees.insert(url.to_owned(), tree.to_owned());
        fake
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn fill(&self, url: &str, dir: &Path) -> std::result::Result<(), ProvisionError> {
        if self.fail {
            return Err(ProvisionError::Git("fatal: unable to access remote".into()));
        }
        let tree = self
            .trees
            .get(url)
            .ok_or_else(|| ProvisionError::Git(format!("no fixture for {url}")))?;
        copy_all(tree, dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/url"), url).unwrap();
        Ok(())
    }
}

impl GitBackend for FakeSource {
    fn clone_repo(
        &self,
        url: &str,
        _git_ref: &str,
        dir: &Path,
    ) -> std::result::Result<(), ProvisionError> {
        self.calls.lock().unwrap().push(format!("clone {url}"));
        self.fill(url, dir)
    }
    fn is_git_repo(&self, dir: &Path) -> bool {
        dir.join(".git").is_dir()
    }
    fn remote_url(&self, dir: &Path) -> std::result::Result<String, ProvisionError> {
        Ok(std::fs::read_to_string(dir.join(".git/url"))?)
    }
    fn fetch_and_reset(
        &self,
        dir: &Path,
        _git_ref: &str,
    ) -> std::result::Result<(), ProvisionError> {
        self.calls.lock().unwrap().push("fetch".into());
        let url = self.remote_url(dir)?;
        self.fill(&url, dir)
    }
    fn head_commit(&self, _dir: &Path) -> std::result::Result<String, ProvisionError> {
        Ok("fakecommit0000".into())
    }
}

/// Copy a fixture tree, recreating symlinks as symlinks.
fn copy_all(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_symlink() {
            let target = std::fs::read_link(entry.path()).unwrap();
            let _ = std::fs::remove_file(&to);
            std::os::unix::fs::symlink(target, &to).unwrap();
        } else if kind.is_dir() {
            copy_all(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).unwrap();
        }
    }
}

fn write(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn skill(tree: &Path, stem: &str, body: &str) {
    write(&tree.join(stem).join("SKILL.md"), body);
}

fn config(root: &Path, body: &str) {
    write(&root.join("config.toml"), body);
}

fn spec(name: &str, url: &str) -> SkillSourceSpec {
    SkillSourceSpec {
        name: name.into(),
        url: url.into(),
        git_ref: None,
        path: None,
        unknown_keys: Vec::new(),
    }
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
        .unwrap()
        .with_timezone(&Utc)
}

const URL: &str = "https://example.invalid/org/team-skills.git";

#[test]
fn validate_rejects_option_injection() {
    for url in [
        "-oProxyCommand=touch /tmp/x",
        "--upload-pack=touch /tmp/x",
        "ssh://-oProxyCommand=x/repo",
        "ssh://git@-oProxyCommand=x/repo",
        "git@-host:org/repo",
        "git@host:-org/repo",
    ] {
        assert!(validate_url(url).is_err(), "url {url} must be refused");
    }
    for git_ref in ["-x", "--upload-pack=x"] {
        assert!(
            validate_ref(git_ref).is_err(),
            "ref {git_ref} must be refused"
        );
    }
    assert!(validate_name("-x").is_err());
    let mut bad = spec("team", URL);
    bad.git_ref = Some("--output=/tmp/x".into());
    assert!(bad.validate().is_err());
}

#[test]
fn validate_rejects_unexpected_schemes() {
    for url in [
        "http://example.com/repo.git",
        "git://example.com/repo.git",
        "ext::sh -c touch% /tmp/x",
        "ext::sh",
        "fd::3",
        "/abs/path/repo",
        "relative/repo",
        "file://relative",
        "https://",
        "https://example.com/repo with space",
    ] {
        assert!(validate_url(url).is_err(), "url {url} must be refused");
    }
}

#[test]
fn validate_rejects_path_traversal() {
    for path in [
        "../x", "/abs", "a/../b", "./a", ".git", "a/.git/b", "a\\b", "",
    ] {
        assert!(
            validate_subpath(path).is_err(),
            "path {path:?} must be refused"
        );
    }
    for git_ref in ["a..b", "a//b", "/main", "main/", "x.lock", "a@{0}"] {
        assert!(
            validate_ref(git_ref).is_err(),
            "ref {git_ref} must be refused"
        );
    }
    assert!(validate_url("file:///srv/../etc/repo").is_err());
    assert!(validate_name("../x").is_err());
    let mut unknown = spec("team", URL);
    unknown.unknown_keys = vec!["token".into()];
    assert!(unknown.validate().is_err(), "an unknown key is refused");
}

#[test]
fn validate_accepts_supported_forms() {
    for url in [
        URL,
        "ssh://git@example.com/org/repo.git",
        "git@example.com:org/repo.git",
        "file:///srv/mirror/skills.git",
    ] {
        validate_url(url).unwrap_or_else(|e| panic!("{url}: {e}"));
    }
    for git_ref in ["main", "release/1.2", "v1.0.0", "0123abcd"] {
        validate_ref(git_ref).unwrap();
    }
    validate_subpath("skills/team").unwrap();
}

#[test]
fn resolve_skills_root_refuses_a_symlink_escape() {
    let tmp = TempDir::new().unwrap();
    let clone = tmp.path().join("clone");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&clone).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, clone.join("skills")).unwrap();
    assert!(resolve_skills_root(&clone, Some("skills")).is_err());
    std::fs::create_dir_all(clone.join("inside")).unwrap();
    assert!(resolve_skills_root(&clone, Some("inside")).is_ok());
}

#[test]
fn discover_skips_unsafe_and_symlinked_entries() {
    let tmp = TempDir::new().unwrap();
    let tree = tmp.path().join("tree");
    let outside = tmp.path().join("outside");
    skill(&tree, "good", "good");
    skill(&tree, ".hidden", "hidden");
    skill(&outside, "evil", "evil");
    std::os::unix::fs::symlink(outside.join("evil"), tree.join("linked")).unwrap();
    std::fs::create_dir_all(tree.join("linked-md")).unwrap();
    std::os::unix::fs::symlink(
        outside.join("evil/SKILL.md"),
        tree.join("linked-md/SKILL.md"),
    )
    .unwrap();
    std::fs::create_dir_all(tree.join("no-skill-md")).unwrap();
    let stems: Vec<String> = discover_skills(&tree)
        .unwrap()
        .into_iter()
        .map(|s| s.0)
        .collect();
    assert_eq!(stems, vec!["good".to_owned()]);
}

#[test]
fn load_sources_keeps_registration_order() {
    let tmp = TempDir::new().unwrap();
    config(
        tmp.path(),
        "[skills.sources.zeta]\nurl = \"https://a.example/z.git\"\nref = \"main\"\n\n\
         [skills.sources.alpha]\nurl = \"https://a.example/a.git\"\npath = \"skills\"\n",
    );
    let specs = load_sources(tmp.path()).unwrap();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["zeta", "alpha"]);
    assert_eq!(specs[0].git_ref.as_deref(), Some("main"));
    assert_eq!(specs[1].path.as_deref(), Some("skills"));
}

#[test]
fn load_sources_ignores_the_legacy_list() {
    let tmp = TempDir::new().unwrap();
    config(tmp.path(), "[skills]\nsources = [\"bundled\"]\n");
    assert!(load_sources(tmp.path()).unwrap().is_empty());
}

#[test]
fn config_with_a_source_table_still_parses() {
    let tmp = TempDir::new().unwrap();
    config(
        tmp.path(),
        "[models]\ndefault = \"sonnet\"\n\n[skills.sources.team]\nurl = \"https://a.example/t.git\"\n",
    );
    let cfg = crate::core::config::MpmConfig::load(tmp.path());
    assert_eq!(
        cfg.models.default.as_deref(),
        Some("sonnet"),
        "other settings survive"
    );
    assert!(cfg.skills.sources.is_empty());
}

#[test]
fn add_source_appends_in_order_and_refuses_duplicates() {
    let tmp = TempDir::new().unwrap();
    config(tmp.path(), "# keep me\n[models]\ndefault = \"sonnet\"\n");
    add_source(tmp.path(), &spec("zeta", "https://a.example/z.git")).unwrap();
    add_source(tmp.path(), &spec("alpha", "https://a.example/a.git")).unwrap();
    let raw = std::fs::read_to_string(tmp.path().join("config.toml")).unwrap();
    assert!(raw.contains("# keep me"), "{raw}");
    assert!(raw.contains("[skills.sources.zeta]"), "{raw}");
    let names: Vec<String> = load_sources(tmp.path())
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(names, vec!["zeta", "alpha"]);
    assert!(add_source(tmp.path(), &spec("zeta", "https://a.example/z.git")).is_err());
    assert!(add_source(tmp.path(), &spec("bad", "ext::sh")).is_err());
}

#[test]
fn remove_source_drops_the_entry() {
    let tmp = TempDir::new().unwrap();
    add_source(tmp.path(), &spec("team", URL)).unwrap();
    assert!(remove_source(tmp.path(), "team").unwrap());
    assert!(!remove_source(tmp.path(), "team").unwrap());
    assert!(load_sources(tmp.path()).unwrap().is_empty());
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    user: PathBuf,
    tree: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join(".trusty-mpm");
    let user = root.join("skills");
    let tree = tmp.path().join("remote");
    Fixture {
        root,
        user,
        tree,
        _tmp: tmp,
    }
}

#[test]
fn sync_copies_skills_and_records_them() {
    let f = fixture();
    skill(&f.tree, "team-skill", "---\nname: team-skill\n---\nBody.\n");
    write(&f.tree.join("team-skill/references/more.md"), "more");
    std::os::unix::fs::symlink("/etc/hosts", f.tree.join("team-skill/escape.md")).unwrap();
    config(
        &f.root,
        &format!("[skills.sources.team]\nurl = \"{URL}\"\n"),
    );
    let git = FakeSource::with(URL, &f.tree);

    let out = sync_sources(&f.root, &f.user, &git, now(), None).unwrap();

    assert_eq!(out[0].copied, vec!["team-skill".to_owned()]);
    let dir = f.user.join("team-skill");
    assert!(dir.join("SKILL.md").is_file());
    assert!(dir.join("references/more.md").is_file());
    assert!(
        std::fs::symlink_metadata(dir.join("escape.md")).is_err(),
        "symlink not copied"
    );
    let marker = std::fs::read_to_string(dir.join(PROVENANCE_FILE)).unwrap();
    assert!(marker.contains("\"source\": \"team\""), "{marker}");
    assert!(
        SkillManifest::load(&f.user)
            .unwrap()
            .is_managed("team-skill")
    );
    let state = load_state(&f.root).unwrap();
    let team = &state.sources["team"];
    assert_eq!(
        team.last_success.as_deref(),
        Some(now().to_rfc3339().as_str())
    );
    assert_eq!(team.commit.as_deref(), Some("fakecommit0000"));

    // A second sync refreshes in place: fetch, not a second clone.
    write(
        &f.tree.join("team-skill/SKILL.md"),
        "---\nname: team-skill\n---\nV2.\n",
    );
    sync_sources(&f.root, &f.user, &git, now(), None).unwrap();
    assert_eq!(git.calls(), vec![format!("clone {URL}"), "fetch".into()]);
    let body = std::fs::read_to_string(dir.join("SKILL.md")).unwrap();
    assert!(body.contains("V2."), "{body}");
}

#[test]
fn a_failed_sync_does_not_advance_state() {
    let f = fixture();
    skill(&f.tree, "team-skill", "body");
    config(
        &f.root,
        &format!("[skills.sources.team]\nurl = \"{URL}\"\n"),
    );
    let failing = FakeSource {
        fail: true,
        ..FakeSource::with(URL, &f.tree)
    };

    let out = sync_sources(&f.root, &f.user, &failing, now(), None).unwrap();

    assert!(
        out[0].error.is_some(),
        "the failure is reported, not raised"
    );
    assert!(out[0].copied.is_empty());
    assert!(!f.user.join("team-skill").exists(), "nothing copied");
    assert!(
        !SkillManifest::load(&f.user)
            .unwrap()
            .is_managed("team-skill")
    );
    let team = load_state(&f.root).unwrap().sources["team"].clone();
    assert_eq!(
        team.last_success, None,
        "a failure never marks the source fresh"
    );
    assert!(team.skills.is_empty(), "a failure records no skills");
    assert!(team.last_error.is_some());

    // After a success, a later failure keeps the earlier success time.
    let ok = FakeSource::with(URL, &f.tree);
    sync_sources(&f.root, &f.user, &ok, now(), None).unwrap();
    let later = now() + Duration::hours(2);
    sync_sources(&f.root, &f.user, &failing, later, None).unwrap();
    let team = load_state(&f.root).unwrap().sources["team"].clone();
    assert_eq!(
        team.last_success.as_deref(),
        Some(now().to_rfc3339().as_str())
    );
    assert_eq!(
        team.last_attempt.as_deref(),
        Some(later.to_rfc3339().as_str())
    );
    assert_eq!(team.skills, vec!["team-skill".to_owned()]);
}

#[test]
fn validation_rejects_before_any_git_call() {
    let f = fixture();
    config(
        &f.root,
        &format!("[skills.sources.team]\nurl = \"{URL}\"\nref = \"--upload-pack=x\"\n"),
    );
    let git = FakeSource::with(URL, &f.tree);
    let out = sync_sources(&f.root, &f.user, &git, now(), None).unwrap();
    assert!(git.calls().is_empty(), "no git call for an invalid source");
    assert!(out[0].error.as_deref().unwrap_or_default().contains("ref"));
}

#[test]
fn an_operator_skill_is_never_overwritten() {
    let f = fixture();
    skill(&f.tree, "mine", "sourced");
    skill(&f.tree, "flat", "sourced");
    skill(&f.tree, "fresh", "sourced");
    write(&f.user.join("mine/SKILL.md"), "operator");
    write(&f.user.join("flat.md"), "operator flat");
    config(
        &f.root,
        &format!("[skills.sources.team]\nurl = \"{URL}\"\n"),
    );
    let git = FakeSource::with(URL, &f.tree);

    let out = sync_sources(&f.root, &f.user, &git, now(), None).unwrap();

    assert_eq!(
        out[0].skipped_operator,
        vec!["flat".to_owned(), "mine".to_owned()]
    );
    assert_eq!(
        std::fs::read_to_string(f.user.join("mine/SKILL.md")).unwrap(),
        "operator"
    );
    assert!(!f.user.join("flat").exists());
    assert!(f.user.join("fresh/SKILL.md").is_file());
    let manifest = SkillManifest::load(&f.user).unwrap();
    assert!(!manifest.is_managed("mine"));
    assert_eq!(
        load_state(&f.root).unwrap().sources["team"]
            .skipped_operator
            .len(),
        2
    );
}

#[test]
fn first_registered_source_wins_a_clash() {
    let f = fixture();
    let other = f.tree.with_file_name("other");
    let other_url = "https://example.invalid/org/other.git";
    skill(&f.tree, "shared", "from zeta");
    skill(&other, "shared", "from alpha");
    skill(&other, "only-alpha", "alpha");
    // `zeta` is registered first; alphabetical order would pick `alpha`.
    config(
        &f.root,
        &format!(
            "[skills.sources.zeta]\nurl = \"{URL}\"\n\n[skills.sources.alpha]\nurl = \"{other_url}\"\n"
        ),
    );
    let mut git = FakeSource::with(URL, &f.tree);
    git.trees.insert(other_url.to_owned(), other.clone());

    let out = sync_sources(&f.root, &f.user, &git, now(), None).unwrap();

    assert_eq!(
        std::fs::read_to_string(f.user.join("shared/SKILL.md")).unwrap(),
        "from zeta"
    );
    assert!(f.user.join("only-alpha/SKILL.md").is_file());
    assert_eq!(
        out[1].shadowed,
        vec![("shared".to_owned(), "zeta".to_owned())]
    );
    let alpha = &load_state(&f.root).unwrap().sources["alpha"];
    assert_eq!(
        alpha.shadowed,
        vec![("shared".to_owned(), "zeta".to_owned())]
    );

    // The winner keeps its claim while its own sync fails.
    let failing_zeta = FakeSource {
        fail: true,
        ..FakeSource::default()
    };
    sync_sources(&f.root, &f.user, &failing_zeta, now(), None).unwrap();
    assert_eq!(
        std::fs::read_to_string(f.user.join("shared/SKILL.md")).unwrap(),
        "from zeta"
    );
}

#[test]
fn prep_skips_a_source_attempted_recently() {
    let f = fixture();
    skill(&f.tree, "team-skill", "body");
    config(
        &f.root,
        &format!("[skills.sources.team]\nurl = \"{URL}\"\n"),
    );
    let git = FakeSource::with(URL, &f.tree);
    sync_sources(&f.root, &f.user, &git, now(), Some(60)).unwrap();
    let soon = sync_sources(
        &f.root,
        &f.user,
        &git,
        now() + Duration::minutes(5),
        Some(60),
    )
    .unwrap();
    assert!(!soon[0].attempted);
    let later = sync_sources(
        &f.root,
        &f.user,
        &git,
        now() + Duration::minutes(61),
        Some(60),
    )
    .unwrap();
    assert!(later[0].attempted);
}

fn git(dir: &Path, args: &[&str]) {
    let out = trusty_common::git::command()
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn sync_via_a_local_bare_repo() {
    let f = fixture();
    let work = f.tree.clone();
    skill(
        &work,
        "skills/team-skill",
        "---\nname: team-skill\n---\nV1.\n",
    );
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    git(&work, &["add", "."]);
    git(&work, &["commit", "-q", "-m", "v1"]);
    let bare = work.with_file_name("bare.git");
    git(
        work.parent().unwrap(),
        &["clone", "-q", "--bare", "remote", "bare.git"],
    );
    let url = format!("file://{}", bare.display());
    config(
        &f.root,
        &format!("[skills.sources.team]\nurl = \"{url}\"\nref = \"main\"\npath = \"skills\"\n"),
    );
    let backend = source_git_backend();

    sync_sources(&f.root, &f.user, &backend, now(), None).unwrap();
    let first = load_state(&f.root).unwrap().sources["team"].clone();
    assert!(f.user.join("team-skill/SKILL.md").is_file());
    assert_eq!(first.commit.as_ref().map(String::len), Some(40));

    write(
        &work.join("skills/team-skill/SKILL.md"),
        "---\nname: team-skill\n---\nV2.\n",
    );
    git(&work, &["commit", "-q", "-am", "v2"]);
    git(&work, &["push", "-q", bare.to_str().unwrap(), "main"]);
    sync_sources(&f.root, &f.user, &backend, now(), None).unwrap();
    let body = std::fs::read_to_string(f.user.join("team-skill/SKILL.md")).unwrap();
    assert!(body.contains("V2."), "{body}");
    assert_ne!(
        load_state(&f.root).unwrap().sources["team"].commit,
        first.commit
    );

    // A session's deploy carries the sourced skill and records it.
    let dest = f.root.join("claude-config/skills");
    let bundled = f.root.join("bundled");
    std::fs::create_dir_all(&bundled).unwrap();
    crate::core::skill_tiers::deploy_all_skill_tiers(&bundled, &f.user, &dest, |_| true).unwrap();
    assert!(dest.join("team-skill/SKILL.md").is_file());
    assert!(
        !dest.join("team-skill").join(PROVENANCE_FILE).exists(),
        "marker stays in the user tier"
    );
    assert!(SkillManifest::load(&dest).unwrap().is_managed("team-skill"));
}

#[test]
fn validate_rejects_url_credentials() {
    // #10184: userinfo would land in config.toml, state.json and reports.
    for url in [
        "https://s3cr3t@example.com/org/repo.git",
        "https://user:s3cr3t@example.com/org/repo.git",
        "file://s3cr3t@localhost/srv/repo.git",
        "ssh://git:s3cr3t@example.com/org/repo.git",
        "git:s3cr3t@example.com:org/repo.git",
        "https://s3cr3t@-host/org/repo.git",
    ] {
        let err = match validate_url(url) {
            Ok(()) => panic!("url {url} must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(
            !err.contains("s3cr3t"),
            "{url}: error echoes the secret: {err}"
        );
    }
    for url in [
        "ssh://git@example.com/org/repo.git",
        "ssh://git@example.com:22/org/repo.git",
        "git@example.com:org/repo.git",
    ] {
        validate_url(url).unwrap_or_else(|e| panic!("{url}: {e}"));
    }
}

#[test]
fn a_partial_sync_is_a_failure_and_keeps_prior_freshness() {
    let f = fixture();
    skill(&f.tree, "good", "good v1");
    skill(&f.tree, "broken", "broken v1");
    config(
        &f.root,
        &format!("[skills.sources.team]\nurl = \"{URL}\"\n"),
    );
    let git = FakeSource::with(URL, &f.tree);
    sync_sources(&f.root, &f.user, &git, now(), None).unwrap();
    // The next copy of `broken` fails: its SKILL.md is not UTF-8.
    std::fs::write(f.tree.join("broken/SKILL.md"), [0xff, 0xfe, 0xfd]).unwrap();
    write(&f.tree.join("good/SKILL.md"), "good v2");
    let later = now() + Duration::hours(2);

    let out = sync_sources(&f.root, &f.user, &git, later, None).unwrap();

    let error = out[0].error.clone().unwrap_or_default();
    assert!(
        error.contains("broken"),
        "the failure is reported: {error:?}"
    );
    assert_eq!(out[0].copied, vec!["good".to_owned()]);
    let team = load_state(&f.root).unwrap().sources["team"].clone();
    assert_eq!(
        team.last_success.as_deref(),
        Some(now().to_rfc3339().as_str()),
        "a partial sync never marks the source fresh"
    );
    assert_eq!(
        team.last_attempt.as_deref(),
        Some(later.to_rfc3339().as_str())
    );
    assert!(
        team.last_error
            .as_deref()
            .unwrap_or_default()
            .contains("broken"),
        "{team:?}"
    );
    assert_eq!(team.skills, vec!["good".to_owned(), "broken".to_owned()]);
    assert_eq!(
        std::fs::read_to_string(f.user.join("broken/SKILL.md")).unwrap(),
        "broken v1"
    );
}

#[test]
fn skill_names_differing_only_by_case_clash() {
    // #10184: APFS is case-insensitive, so `Shared` and `shared` are one name.
    let f = fixture();
    let other = f.tree.with_file_name("other");
    let other_url = "https://example.invalid/org/other.git";
    skill(&f.tree, "Shared", "from zeta");
    skill(&other, "shared", "from alpha");
    skill(&other, "mine", "sourced");
    write(&f.user.join("Mine/SKILL.md"), "operator");
    config(
        &f.root,
        &format!(
            "[skills.sources.zeta]\nurl = \"{URL}\"\n\n[skills.sources.alpha]\nurl = \"{other_url}\"\n"
        ),
    );
    let mut git = FakeSource::with(URL, &f.tree);
    git.trees.insert(other_url.to_owned(), other.clone());

    let out = sync_sources(&f.root, &f.user, &git, now(), None).unwrap();

    assert_eq!(
        out[1].shadowed,
        vec![("shared".to_owned(), "zeta".to_owned())]
    );
    assert_eq!(out[1].skipped_operator, vec!["mine".to_owned()]);
    let mut names: Vec<String> = std::fs::read_dir(&f.user)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    assert_eq!(names, vec!["Mine".to_owned(), "Shared".to_owned()]);
    assert_eq!(
        std::fs::read_to_string(f.user.join("Shared/SKILL.md")).unwrap(),
        "from zeta"
    );
    assert_eq!(
        std::fs::read_to_string(f.user.join("Mine/SKILL.md")).unwrap(),
        "operator"
    );
}

/// The backend the stall test drives: a short per-call deadline.
fn bounded_backend() -> impl GitBackend + 'static {
    crate::core::skill_sources_git::SourceGitBackend::new(std::time::Duration::from_secs(2))
}

/// Opens a FIFO's write end on drop, releasing any reader blocked on it.
struct ReleaseFifo(PathBuf);

impl Drop for ReleaseFifo {
    fn drop(&mut self) {
        use std::os::unix::fs::OpenOptionsExt;
        for _ in 0..40 {
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&self.0);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}

#[test]
fn a_stalled_git_call_is_killed_at_the_deadline() {
    // #10184: a remote that never answers must not hang session prep. A bare
    // repo whose HEAD is a FIFO blocks git's read forever, with no network.
    let f = fixture();
    let parent = f.tree.parent().unwrap().to_owned();
    git(&parent, &["init", "-q", "--bare", "stalled.git"]);
    let head = parent.join("stalled.git/HEAD");
    std::fs::remove_file(&head).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&head)
        .status()
        .unwrap();
    assert!(made.success());
    let _release = ReleaseFifo(head);
    let url = format!("file://{}", parent.join("stalled.git").display());
    config(
        &f.root,
        &format!("[skills.sources.team]\nurl = \"{url}\"\n"),
    );
    let (root, user) = (f.root.clone(), f.user.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let backend = bounded_backend();
        let out = sync_sources(&root, &user, &backend, now(), None);
        let _ = tx.send(out.map(|o| o[0].error.clone()).map_err(|e| e.to_string()));
    });

    let got = rx.recv_timeout(std::time::Duration::from_secs(30));

    let error = got
        .expect("sync must return once the git deadline passes")
        .expect("a timeout is a per-source failure, not a sync error")
        .expect("the timeout is reported");
    assert!(error.contains("timed out"), "{error}");
    let team = load_state(&f.root).unwrap().sources["team"].clone();
    assert_eq!(team.last_success, None, "a timeout never marks it fresh");
    assert!(team.last_error.is_some());
}
