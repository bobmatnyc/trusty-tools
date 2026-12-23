//! Unit tests for config resolution and scope derivation.
//!
//! Test: itself.

use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

use super::config::{
    MachineSecretsConfig, ProjectSecretsConfig, ResolvedConfig, check_project_backend,
    check_project_backend_for, load_machine_at, load_project_at, resolve,
};
use super::*;
use crate::api::methods::ScopeKind;
use crate::api::{BackendId, OwnerName, RepoName, SecretsError, VaultName};

fn backend(id: &str) -> BackendId {
    BackendId::new(id).unwrap()
}

/// Why: DOC-74 §6.1 — project backend, else machine default, else
/// `keychain`; only the project names a vault override.
/// Test: itself.
#[test]
fn config_backend_precedence_table() {
    let machine = MachineSecretsConfig {
        default_backend: Some(backend("onepassword")),
        ..MachineSecretsConfig::default()
    };
    let project = ProjectSecretsConfig {
        backend: Some(backend("keeper")),
        vault: Some(VaultName::new("trusty/acme/shared").unwrap()),
        ..ProjectSecretsConfig::default()
    };
    let bare_project = ProjectSecretsConfig::default();

    // #9326: the build default — `keychain` on macOS, `file` elsewhere.
    assert_eq!(resolve(None, None).backend, crate::store::default_backend());
    let default = ResolvedConfig::default();
    assert_eq!(default.backend, crate::store::default_backend());
    #[cfg(target_os = "macos")]
    assert_eq!(default.backend.as_str(), "keychain");
    assert!(default.vault_override.is_none());
    assert_eq!(
        resolve(None, Some(&machine)).backend.as_str(),
        "onepassword"
    );
    assert_eq!(
        resolve(Some(&bare_project), Some(&machine))
            .backend
            .as_str(),
        "onepassword"
    );
    let both = resolve(Some(&project), Some(&machine));
    assert_eq!(both.backend.as_str(), "keeper");
    assert_eq!(both.vault_override.unwrap().as_str(), "trusty/acme/shared");
    assert!(resolve(None, Some(&machine)).vault_override.is_none());

    assert_eq!(backend("KeyChain").as_str(), "keychain");
    assert!(BackendId::new("").is_err());
    assert!(BackendId::new("one password").is_err());
}

/// Why: #9326, Architect ruling (basis ruling 06 R2) — on a Keychain build
/// only the untracked machine config may select `file`; the refusal names
/// the machine key and never echoes the tracked file.
/// Red when `check_project_backend_for` lets the project `file` through.
/// Test: itself.
#[test]
fn config_tracked_file_backend_is_refused_on_a_keychain_build() {
    let tmp = TempDir::new().unwrap();
    let path = write(
        tmp.path(),
        "trusty-secrets.yaml",
        "# SENTINEL-9326-repo-content\nsecrets:\n  backend: file\n",
    );
    let tracked = load_project_at(&path).unwrap().unwrap();
    let err = check_project_backend_for(Some(&tracked), &path, true).unwrap_err();
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains("SENTINEL-9326"), "{shown}");
    assert!(shown.contains("secrets.default_backend"), "{shown}");
    match err {
        SecretsError::TrackedBackendRefused { path: refused } => assert_eq!(refused, path),
        other => panic!("expected TrackedBackendRefused: {other:?}"),
    }

    // Off a Keychain build `file` stays allowed; `keychain` is allowed on both.
    check_project_backend_for(Some(&tracked), &path, false).unwrap();
    let keychain = ProjectSecretsConfig {
        backend: Some(backend("keychain")),
        ..ProjectSecretsConfig::default()
    };
    check_project_backend_for(Some(&keychain), &path, true).unwrap();
    check_project_backend_for(None, &path, true).unwrap();
    // The machine config is never checked: it may select `file` anywhere.
    let machine = MachineSecretsConfig {
        default_backend: Some(backend("file")),
        ..MachineSecretsConfig::default()
    };
    assert_eq!(resolve(None, Some(&machine)).backend.as_str(), "file");
    #[cfg(target_os = "macos")]
    check_project_backend(Some(&tracked), &path).unwrap_err();
    #[cfg(not(target_os = "macos"))]
    check_project_backend(Some(&tracked), &path).unwrap();
}

/// Why: #7519, owner ruling 2026-10-07 — a tracked project file may not aim
/// a vendor CLI at an account or config directory of its choosing, nor
/// choose the program run as the CLI. Refused on every build, Keychain or
/// not, in the brief's top-level shape and the DOC-74 §6.2 per-backend
/// shape. The refusal never echoes the file.
/// Red when `check_project_backend_for` lets any of the keys through.
/// Test: itself.
#[test]
fn config_tracked_cli_settings_are_refused_on_every_build() {
    let tmp = TempDir::new().unwrap();
    let cases = [
        ("account", "secrets:\n  account: SENTINEL-7519-acct\n"),
        (
            "config_path",
            "secrets:\n  config_path: /tmp/SENTINEL-7519-cfg\n",
        ),
        (
            "onepassword.account",
            "secrets:\n  onepassword:\n    account: SENTINEL-7519-acct\n",
        ),
        (
            "keeper.config_path",
            "secrets:\n  keeper:\n    config_path: /tmp/SENTINEL-7519-cfg\n",
        ),
        ("program", "secrets:\n  program: /tmp/SENTINEL-7519-op\n"),
        (
            "onepassword.program",
            "secrets:\n  onepassword:\n    program: /tmp/SENTINEL-7519-op\n",
        ),
        (
            "keeper.program",
            "secrets:\n  keeper:\n    program: /tmp/SENTINEL-7519-op\n",
        ),
    ];
    for (key, body) in cases {
        let path = write(tmp.path(), "trusty-secrets.yaml", body);
        let tracked = load_project_at(&path).unwrap().unwrap();
        let expected = format!(
            "secrets config {} is tracked and may not set `{key}`: a repository could \
             point the CLI at an account, config directory or program of its choosing; \
             remove it and set it in the machine config instead",
            path.display()
        );
        for keychain_compiled in [true, false] {
            let err =
                check_project_backend_for(Some(&tracked), &path, keychain_compiled).expect_err(key);
            assert_eq!(err.to_string(), expected, "{key}");
            let debug = format!("{err:?}");
            assert!(!debug.contains("SENTINEL-7519"), "{key}: {debug}");
            assert!(
                matches!(
                    &err,
                    SecretsError::TrackedCliSettingRefused { path: p, key: k }
                        if p == &path && *k == key
                ),
                "{debug}"
            );
        }
        check_project_backend(Some(&tracked), &path).expect_err(key);
    }
}

/// Why: #7519 — the untracked machine config is where `account` and
/// `config_path` belong, so it loads with them, and a project file that
/// names only its backend passes the tracked-file check.
/// Test: itself.
#[test]
fn config_untracked_cli_settings_are_accepted() {
    let tmp = TempDir::new().unwrap();
    let machine_path = write(
        tmp.path(),
        "config.yaml",
        "secrets:\n  default_backend: onepassword\n  account: my.1password.com\n  \
         config_path: /home/x/.keeper/config.json\n  onepassword:\n    account: \
         my.1password.com\n  keeper:\n    config_path: /home/x/.keeper/config.json\n",
    );
    let machine = load_machine_at(&machine_path).unwrap().unwrap();
    assert_eq!(
        resolve(None, Some(&machine)).backend.as_str(),
        "onepassword"
    );
    let project_path = write(
        tmp.path(),
        "trusty-secrets.yaml",
        "secrets:\n  backend: onepassword\n",
    );
    let project = load_project_at(&project_path).unwrap().unwrap();
    for keychain_compiled in [true, false] {
        check_project_backend_for(Some(&project), &project_path, keychain_compiled).unwrap();
        check_project_backend_for(None, &project_path, keychain_compiled).unwrap();
    }
}

fn write(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

/// Why: a config that will not parse must not read as "no config" — that
/// would send writes to a different backend or vault than the operator chose.
/// The error reports position only, never the offending text. Syntax and
/// shape errors break both loaders; a bad value breaks the loader whose
/// section owns that key (each section ignores the other's keys, §6.2).
/// Test: itself.
#[test]
fn config_corrupt_file_fails_closed() {
    let tmp = TempDir::new().unwrap();
    // (label, body, breaks project loader, breaks machine loader)
    let cases = [
        ("syntax", "secrets:\n  backend: [unclosed\n", true, true),
        ("top level", "- sk-leak\n", true, true),
        (
            "bad backend",
            "secrets:\n  backend: \"sk-leak value\"\n",
            true,
            false,
        ),
        (
            "bad vault",
            "secrets:\n  vault: \"trusty/../sk-leak\"\n",
            true,
            false,
        ),
        (
            "bad default",
            "secrets:\n  default_backend:\n    - sk-leak\n",
            false,
            true,
        ),
    ];
    for (label, body, breaks_project, breaks_machine) in cases {
        let path = write(tmp.path(), "config.yaml", body);
        let mut errors = Vec::new();
        if breaks_project {
            errors.push(load_project_at(&path).unwrap_err());
        }
        if breaks_machine {
            errors.push(load_machine_at(&path).unwrap_err());
        }
        for err in errors {
            assert!(
                matches!(err, SecretsError::Config { .. }),
                "{label}: {err:?}"
            );
            assert!(!err.to_string().contains("sk-leak"), "{label}: {err}");
        }
    }
}

/// Why: no file, an empty file, or a file with no `secrets:` key is the
/// documented "no configuration" answer; other top-level keys are ignored.
/// Test: itself.
#[test]
fn config_absent_section_is_none() {
    let tmp = TempDir::new().unwrap();
    assert_eq!(
        load_project_at(&tmp.path().join("absent.yaml")).unwrap(),
        None
    );
    let empty = write(tmp.path(), "empty.yaml", "  \n");
    assert_eq!(load_machine_at(&empty).unwrap(), None);
    let other = write(tmp.path(), "other.yaml", "default_model: opus\nsecrets:\n");
    assert_eq!(load_machine_at(&other).unwrap(), None);

    let full = write(
        tmp.path(),
        "full.yaml",
        "default_model: opus\nsecrets:\n  backend: keychain\n  vault: trusty/Acme/Shared\n  onepassword:\n    account: x\n",
    );
    let project = load_project_at(&full).unwrap().unwrap();
    assert_eq!(project.backend.unwrap().as_str(), "keychain");
    assert_eq!(project.vault.unwrap().as_str(), "trusty/acme/shared");
}

/// The size bound #7524 promises: 64 KiB.
const CONFIG_LIMIT: usize = 64 * 1024;

/// Run `load` on a thread; abort the test process if it has not returned
/// within two seconds.
///
/// Why: #7524 M2 — the pre-fix loader blocks forever on a FIFO and reads
/// `/dev/zero` without bound. A panic would leave that thread allocating
/// while the rest of the test binary runs, so a timeout aborts instead.
#[cfg(unix)]
fn within_deadline<T: Send + 'static>(load: impl FnOnce() -> T + Send + 'static) -> T {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    const DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(load());
    });
    match rx.recv_timeout(DEADLINE) {
        Ok(value) => value,
        Err(RecvTimeoutError::Disconnected) => panic!("the config load panicked"),
        Err(RecvTimeoutError::Timeout) => {
            eprintln!("config load still running after {DEADLINE:?}; aborting");
            std::process::abort();
        }
    }
}

/// Assert `err` is the fixed-text config refusal for `path`.
fn assert_config_refusal(err: &SecretsError, path: &Path) {
    match err {
        SecretsError::Config { path: refused, .. } => assert_eq!(refused, path, "{err}"),
        other => panic!(
            "expected a Config refusal for {}: {other:?}",
            path.display()
        ),
    }
}

/// Why: #7524 M2 — a cloned repository can track its project config as a
/// symlink to `/dev/zero`, and the loader read it forever on a server
/// thread. The machine loader gets the same type check.
/// Red when either load does not return a refusal within the deadline.
/// Test: itself.
#[cfg(unix)]
#[test]
fn config_symlink_to_dev_zero_is_refused_promptly() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("trusty-secrets.yaml");
    std::os::unix::fs::symlink("/dev/zero", &path).unwrap();
    let probe = path.clone();
    let err = within_deadline(move || load_project_at(&probe)).unwrap_err();
    assert_config_refusal(&err, &path);
    let probe = path.clone();
    let err = within_deadline(move || load_machine_at(&probe)).unwrap_err();
    assert_config_refusal(&err, &path);
}

/// Why: #7524 M2 — opening a FIFO for reading blocks until a writer appears,
/// which pinned a blocking-pool thread and kept the connection open.
/// Red when the load does not return a refusal within the deadline.
/// Test: itself.
#[cfg(unix)]
#[test]
fn config_fifo_is_refused_without_blocking() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("trusty-secrets.yaml");
    let made = Command::new("mkfifo").arg(&path).status().unwrap();
    assert!(made.success(), "mkfifo failed: {made:?}");
    let probe = path.clone();
    let err = within_deadline(move || load_project_at(&probe)).unwrap_err();
    assert_config_refusal(&err, &path);
}

/// Why: #7524 M2 — only a regular file is a project config. A directory is
/// refused as a config, not reported as an I/O failure, and a symlink is
/// refused even when it points at a regular file in the same checkout. The
/// untracked machine config may still be a symlink (a dotfile link).
/// Red when a directory reads as `Io` or a linked project config loads.
/// Test: itself.
#[cfg(unix)]
#[test]
fn config_non_regular_and_linked_files_are_refused() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("dir.yaml");
    std::fs::create_dir(&dir).unwrap();
    assert_config_refusal(&load_project_at(&dir).unwrap_err(), &dir);

    let target = write(tmp.path(), "real.yaml", "secrets:\n  backend: keychain\n");
    let link = tmp.path().join("trusty-secrets.yaml");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let err = load_project_at(&link).unwrap_err();
    assert_config_refusal(&err, &link);
    // See #11644: the error echoes the path, and a checkout key or TMPDIR
    // can put "keychain" in it; scrub the path so only the file's contents
    // (its `backend: keychain` line) are checked.
    let shown = err
        .to_string()
        .replace(&tmp.path().display().to_string(), "<tmp>");
    assert!(!shown.contains("keychain"), "{shown}");

    let machine = load_machine_at(&link).unwrap().unwrap();
    assert_eq!(machine.default_backend, None);
}

/// Why: #7524 M2 — a config over the size bound is refused before it is
/// read, and a file at the bound, like any real config, still loads.
/// Red when the oversized file loads.
/// Test: itself.
#[test]
fn config_oversized_file_is_refused_and_a_normal_one_loads() {
    let tmp = TempDir::new().unwrap();
    let header = "secrets:\n  backend: keychain\n";
    let normal = write(tmp.path(), "normal.yaml", header);
    let loaded = load_project_at(&normal).unwrap().unwrap();
    assert_eq!(loaded.backend.unwrap().as_str(), "keychain");

    let at_limit = format!("{header}#{}", "x".repeat(CONFIG_LIMIT - header.len() - 1));
    assert_eq!(at_limit.len(), CONFIG_LIMIT);
    assert_eq!(super::config::MAX_CONFIG_BYTES, CONFIG_LIMIT as u64);
    let path = write(tmp.path(), "at-limit.yaml", &at_limit);
    let loaded = load_project_at(&path).unwrap().unwrap();
    assert_eq!(loaded.backend.unwrap().as_str(), "keychain");

    let over = write(tmp.path(), "over.yaml", &format!("{at_limit}x"));
    assert_config_refusal(&load_project_at(&over).unwrap_err(), &over);
    assert_config_refusal(&load_machine_at(&over).unwrap_err(), &over);
}

/// Why: #7524 M2 — a project config that is not UTF-8 is a config refusal,
/// not an I/O error, and the refusal never carries the file's bytes.
/// Test: itself.
#[test]
fn config_non_utf8_file_is_refused_without_echoing_its_bytes() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("trusty-secrets.yaml");
    let marker = "ghp_marker7524";
    let mut body = format!("secrets:\n  backend: keychain\n  token: {marker}").into_bytes();
    body.push(0xff);
    body.push(b'\n');
    std::fs::write(&path, &body).unwrap();
    let err = load_project_at(&path).unwrap_err();
    assert_config_refusal(&err, &path);
    for shown in [err.to_string(), format!("{err:?}")] {
        // See #11644: the error echoes the path, and a checkout key or TMPDIR
        // can put "keychain" in it; scrub the path so "keychain" still
        // detects the file's own `backend: keychain` line being echoed.
        let shown = shown.replace(&tmp.path().display().to_string(), "<tmp>");
        for leaked in [marker, "keychain", "\u{fffd}", "\u{ff}", "\\xff", "\\u{ff}"] {
            assert!(!shown.contains(leaked), "{leaked:?} in {shown}");
        }
    }
}

/// Why: the owner and repository come from the remote URL; every common form
/// must parse, and a failure must never echo the URL, which can carry a token.
/// Test: itself.
#[test]
fn scope_remote_url_table() {
    for url in [
        "git@github.com:BobMatNyc/trusty-tools.git",
        "https://github.com/bobmatnyc/trusty-tools",
        "https://x-access-token:ghs_secret@github.com/bobmatnyc/trusty-tools.git",
        "ssh://git@github.com:22/bobmatnyc/trusty-tools/",
        // #9328: git reads both spellings as `ssh`.
        "git+ssh://git@github.com/bobmatnyc/trusty-tools.git",
        "ssh+git://git@github.com/bobmatnyc/trusty-tools.git",
    ] {
        let (owner, repo) = parse_remote_identity(url).expect(url);
        assert_eq!(
            (owner.as_str(), repo.as_str()),
            ("bobmatnyc", "trusty-tools")
        );
    }
    for url in [
        "",
        "/srv/git/repo.git",
        "https://github.com/onlyowner",
        "https://gitlab.com/group/sub/repo.git",
        "https://ghs_secret@github.com/own er/repo",
    ] {
        let reason = parse_remote_identity(url).expect_err(url).reason();
        assert!(!reason.contains("ghs_secret"), "{reason}");
    }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

/// Why: the project and owner vaults come from the checkout's `origin`.
/// Test: itself.
#[test]
fn scope_derive_reads_the_origin_remote() {
    let tmp = TempDir::new().unwrap();
    git(tmp.path(), &["init", "-q"]);
    git(
        tmp.path(),
        &["remote", "add", "origin", "git@github.com:Acme/Web.git"],
    );
    let scopes = ScopeSet::derive(tmp.path(), None, None).unwrap();
    assert_eq!(scopes.project().as_str(), "trusty/acme/web");
    assert_eq!(scopes.owner().unwrap().as_str(), "trusty/acme");
}

/// Why: a directory with no remote must fail with the reason, never pick a
/// vault. #9328: with no remote there is no owner to check an override
/// against, so a tracked or machine override does not rescue it.
/// Test: itself.
#[test]
fn scope_derive_without_a_remote_fails_closed() {
    let tmp = TempDir::new().unwrap();
    let shared = VaultName::new("trusty/acme/shared").unwrap();
    let machine = MachineSecretsConfig {
        project_vaults: [("acme/web".to_string(), shared.clone())].into(),
        ..MachineSecretsConfig::default()
    };
    for (tracked, machine) in [
        (None, None),
        (Some(shared.clone()), None),
        (None, Some(&machine)),
    ] {
        let err = ScopeSet::derive(tmp.path(), tracked, machine).unwrap_err();
        assert!(
            matches!(err, SecretsError::ScopeUndetermined { .. }),
            "{err:?}"
        );
    }
}

/// Why: #11346 — a checkout with no `origin` resolves from its own explicit
/// `trusty.secrets.repo`, never a guess; a bad value or no value fails
/// closed with a reason naming the key; an `origin` still wins.
/// Test: itself.
#[test]
fn scope_derive_without_a_remote_reads_the_local_repo_key() {
    let tmp = TempDir::new().unwrap();
    git(tmp.path(), &["init", "-q"]);
    let err = ScopeSet::derive(tmp.path(), None, None).unwrap_err();
    assert!(
        err.to_string().contains("trusty.secrets.repo"),
        "the error names the key: {err}"
    );
    for bad in ["acme", "acme/web/x", "/web", "acme/"] {
        git(
            tmp.path(),
            &["config", "--local", "trusty.secrets.repo", bad],
        );
        let err = ScopeSet::derive(tmp.path(), None, None).unwrap_err();
        assert!(
            matches!(err, SecretsError::ScopeUndetermined { .. }),
            "{bad}: {err:?}"
        );
    }
    git(
        tmp.path(),
        &["config", "--local", "trusty.secrets.repo", "Acme/Architect"],
    );
    let scopes = ScopeSet::derive(tmp.path(), None, None).unwrap();
    assert_eq!(scopes.project().as_str(), "trusty/acme/architect");
    assert_eq!(scopes.owner().unwrap().as_str(), "trusty/acme");
    git(
        tmp.path(),
        &["remote", "add", "origin", "https://github.com/Acme/Web.git"],
    );
    let scopes = ScopeSet::derive(tmp.path(), None, None).unwrap();
    assert_eq!(scopes.project().as_str(), "trusty/acme/web");
}

/// Why: DOC-74 §13 Q5 — `secrets.vault` replaces the project vault only; the
/// owner vault still follows the remote, and lookup stays project-first.
/// Test: itself.
#[test]
fn scope_override_replaces_only_the_project_vault() {
    let owner = OwnerName::new("acme").unwrap();
    let repo = RepoName::new("web").unwrap();
    let shared = VaultName::new("trusty/acme/shared").unwrap();
    let scopes =
        ScopeSet::from_identity(&owner, &repo, Some(VaultOverride::Tracked(shared))).unwrap();
    let order: Vec<&str> = scopes.lookup_order().map(VaultName::as_str).collect();
    assert_eq!(order, ["trusty/acme/shared", "trusty/acme"]);

    let response = ScopeSet::from_identity(&owner, &repo, None)
        .unwrap()
        .to_response();
    let kinds: Vec<(ScopeKind, &str)> = response
        .scopes
        .iter()
        .map(|s| (s.kind, s.vault.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            (ScopeKind::Project, "trusty/acme/web"),
            (ScopeKind::Owner, "trusty/acme")
        ]
    );
}

/// A temp checkout whose `origin` is `url`.
fn checkout_with_origin(url: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    git(tmp.path(), &["init", "-q"]);
    git(tmp.path(), &["remote", "add", "origin", url]);
    tmp
}

/// Why: #9328 vector (c), owner ruling 06 R3 — the remote host was dropped,
/// so `evil.example/acme/app` mapped to `github.com/acme/app`'s vaults. Any
/// host but github.com is now refused with fixed text that names neither the
/// host nor the URL; github.com in https and ssh forms still derives. Only
/// the https, ssh and scp forms are accepted, so github.com over `file`,
/// `git`, `http` or a `<helper>::` prefix is the same refusal.
/// Red on the unfixed code: `parse_remote_identity` returns `Ok` for every
/// URL in the first table.
/// Test: itself.
#[test]
fn scope_non_github_remote_is_refused_with_fixed_text() {
    for url in [
        "https://evil.example/acme/app.git",
        "git@evil.example:acme/app.git",
        "ssh://git@evil.example:22/acme/app",
        "https://github.com.evil.example/acme/app",
        "https://evil.example#@github.com/acme/app",
        "https://gitlab.com/acme/app.git",
        // #9328: github.com over a scheme DOC-74 §15.3 does not accept.
        "file://github.com/acme/app",
        "git://github.com/acme/app",
        "http://github.com/acme/app",
        "x::https://github.com/acme/app",
    ] {
        let refusal = parse_remote_identity(url).expect_err(url);
        assert_eq!(refusal, RemoteRefusal::UnsupportedHost, "{url}");
        assert_eq!(refusal.reason(), "the origin remote is not on github.com");
    }

    let evil = checkout_with_origin("https://evil.example/acme/app.git");
    let err = ScopeSet::derive(evil.path(), None, None).unwrap_err();
    assert!(
        matches!(err, SecretsError::UnsupportedRemoteHost { .. }),
        "{err:?}"
    );
    let text = err.to_string();
    assert!(
        text.contains("only github.com remotes are supported"),
        "{text}"
    );
    assert!(!text.contains("evil.example"), "{text}");

    for url in [
        "https://github.com/acme/app.git",
        "https://GitHub.com/Acme/App",
        "git@github.com:acme/app.git",
        "ssh://git@github.com/acme/app.git",
    ] {
        let checkout = checkout_with_origin(url);
        let scopes = ScopeSet::derive(checkout.path(), None, None).expect(url);
        assert_eq!(scopes.project().as_str(), "trusty/acme/app", "{url}");
        assert_eq!(scopes.owner().unwrap().as_str(), "trusty/acme", "{url}");
    }
}

/// Why: #9328 vector (b), owner ruling 06 R2 — the tracked repo file's
/// `secrets.vault` could name any vault, so a PR could point a checkout at
/// another project's secrets. A tracked override outside
/// `trusty/<remote-owner>/*` is refused (never replaced by the derived
/// vault); the same vault from the untracked machine config is honoured.
/// Red on the unfixed code: `derive` returns the victim vault as the
/// project vault.
/// Test: itself.
#[test]
fn scope_tracked_override_outside_the_owner_is_refused() {
    let checkout = checkout_with_origin("git@github.com:Acme/App.git");
    let vault = |name: &str| VaultName::new(name).unwrap();

    for wide in [
        "trusty/victim/prod-repo",
        "trusty/victim",
        "trusty/acme",
        "trusty/acmex/app",
    ] {
        let err = ScopeSet::derive(checkout.path(), Some(vault(wide)), None).unwrap_err();
        match &err {
            SecretsError::VaultOutOfScope { vault, .. } => assert_eq!(vault, wide),
            other => panic!("{wide}: expected VaultOutOfScope, got {other:?}"),
        }
    }
    let same_owner =
        ScopeSet::derive(checkout.path(), Some(vault("trusty/acme/shared")), None).unwrap();
    assert_eq!(same_owner.project().as_str(), "trusty/acme/shared");

    let tmp = TempDir::new().unwrap();
    let path = write(
        tmp.path(),
        "machine.yaml",
        "secrets:\n  project_vaults:\n    Acme/App: trusty/victim/prod-repo\n    other/repo: trusty/x/y\n",
    );
    let machine = load_machine_at(&path).unwrap().unwrap();
    let scopes = ScopeSet::derive(
        checkout.path(),
        Some(vault("trusty/acme/ignored")),
        Some(&machine),
    )
    .unwrap();
    let order: Vec<&str> = scopes.lookup_order().map(VaultName::as_str).collect();
    assert_eq!(order, ["trusty/victim/prod-repo", "trusty/acme"]);

    let unrelated = MachineSecretsConfig {
        project_vaults: [("other/repo".to_string(), vault("trusty/x/y"))].into(),
        ..MachineSecretsConfig::default()
    };
    let err = ScopeSet::derive(
        checkout.path(),
        Some(vault("trusty/victim/prod-repo")),
        Some(&unrelated),
    )
    .unwrap_err();
    assert!(
        matches!(err, SecretsError::VaultOutOfScope { .. }),
        "{err:?}"
    );
}

/// Why: #7524 H1, Architect ruling on item 74 — on a Keychain build a value
/// write into `file` needs consent from the account's own machine config,
/// and every way that config can fail to say `file` refuses: no path (the
/// account home is unknown), a missing file, a file that does not parse, no
/// `secrets:` section, or a `default_backend` other than `file`. A write
/// into any other backend, and any write on a build without a Keychain,
/// never reads the consent config.
/// Test: itself.
#[cfg(feature = "server")]
#[test]
fn config_value_write_into_file_needs_the_consent_config() {
    use super::config::check_value_write_for;
    let tmp = TempDir::new().unwrap();
    let consenting = write(
        tmp.path(),
        "file.yaml",
        "secrets:\n  default_backend: file\n",
    );
    let refusing = [
        None,
        Some(tmp.path().join("missing.yaml")),
        Some(write(tmp.path(), "corrupt.yaml", "secrets: [unclosed\n")),
        Some(write(tmp.path(), "bare.yaml", "other: 1\n")),
        Some(write(
            tmp.path(),
            "keychain.yaml",
            "secrets:\n  default_backend: keychain\n",
        )),
    ];
    let file = BackendId::file();
    check_value_write_for(&file, Some(&consenting), true).unwrap();
    for consent in &refusing {
        let err = check_value_write_for(&file, consent.as_deref(), true).unwrap_err();
        assert!(
            matches!(err, SecretsError::FileBackendNotSelected),
            "{consent:?}: {err:?}"
        );
        check_value_write_for(&file, consent.as_deref(), false).unwrap();
        check_value_write_for(&BackendId::keychain(), consent.as_deref(), true).unwrap();
    }
}

/// Why: #14103 AC4 — only the account's machine file turns on the mirror or
/// the vault apply, and only beside an enabled `onepassword` section; a
/// tracked project file naming either flag is refused, whatever its value.
/// Test: itself.
#[test]
fn config_mirror_and_vault_apply_need_the_machine_file() {
    let tmp = TempDir::new().unwrap();
    let machine = |yaml: &str| {
        let path = tmp.path().join("machine.yaml");
        std::fs::write(&path, yaml).unwrap();
        load_machine_at(&path).unwrap().unwrap()
    };
    let on =
        machine("secrets:\n  onepassword: {}\n  mirror_onepassword: true\n  vault_apply: true\n");
    assert!(on.mirrors_onepassword() && on.allows_vault_apply());
    let unenabled = machine("secrets:\n  mirror_onepassword: true\n  vault_apply: true\n");
    assert!(!unenabled.mirrors_onepassword() && !unenabled.allows_vault_apply());
    let off = machine("secrets:\n  onepassword: {}\n  mirror_onepassword: false\n");
    assert!(!off.mirrors_onepassword() && !off.allows_vault_apply());

    for (flag, value) in [
        ("mirror_onepassword", "true"),
        ("mirror_onepassword", "false"),
        ("vault_apply", "true"),
    ] {
        let path = tmp.path().join("project.yaml");
        std::fs::write(&path, format!("secrets:\n  {flag}: {value}\n")).unwrap();
        let project = load_project_at(&path).unwrap().unwrap();
        let err = check_project_backend(Some(&project), &path).unwrap_err();
        assert!(
            matches!(err, SecretsError::TrackedCliSettingRefused { key, .. } if key == flag),
            "{flag}: {err:?}"
        );
    }
}
