//! The assistants' AWS settings and SSO token cache are theirs alone (Db3).
//!
//! Why: the owner's own `~/.aws` holds other SSO sessions. `AWS_CONFIG_FILE`
//! moves the config but not the SSO token cache: the SDK reads
//! `$HOME/.aws/sso/cache`, and aws-config 1.8 has no public setting for
//! another directory (its `ProviderConfig::with_env` is crate-private). So
//! the cache is isolated only by the process HOME, and ta must refuse to
//! run when that HOME is the owner's.
//! What: [`check`] refuses unless `AWS_CONFIG_FILE` and
//! `AWS_SHARED_CREDENTIALS_FILE` name the `[aws_signin]` files, no static key
//! is in the environment, `AWS_PROFILE` is unset or the declared profile, the
//! profile resolves in those files alone ([`super::aws_files::resolve`]),
//! HOME is not the owner's passwd home and is mode 0700, neither AWS file
//! sits in the owner's `~/.aws`, no link sits on the cache path below HOME
//! ([`refuse_cache_links`]), and the cache directory and every file in it
//! are owner-only. It returns the [`Isolated`] paths.
//! Key mode adds the inference chain ([`super::aws_files::resolve_key_chain`])
//! and requires the credentials file 0600 in a 0700 directory, checked
//! before it is read; the file is read keeping only whether each value is set.
//! The two halves are separate: [`check_sign_in`] never opens the
//! credentials file and [`check_inference`] never reads the token cache, so
//! key trouble cannot stop a sign-in and, in key mode, no sign-in state can
//! stop inference. [`check`] runs both.
//! Test: `super::tests::isolation_tests`, `super::tests::key_tests`.

use std::path::{Path, PathBuf};

use sha1::{Digest, Sha1};

use super::aws_files::{self, SsoSession};
use super::{SignInError, SignInSettings};

/// The SDK's config file variable.
pub const CONFIG_ENV: &str = "AWS_CONFIG_FILE";
/// The SDK's credentials file variable.
pub const CREDENTIALS_ENV: &str = "AWS_SHARED_CREDENTIALS_FILE";
/// Static-key variables that would override the sign-in.
const KEY_ENVS: [&str; 3] = [
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
];

/// Reads one environment variable; a seam so tests set no process env.
pub trait EnvRead {
    /// The variable's value, `None` when unset or not UTF-8.
    fn var(&self, name: &str) -> Option<String>;
}

/// The process environment.
pub struct ProcessEnv;

impl EnvRead for ProcessEnv {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// The checked, isolated sign-in paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Isolated {
    /// The profile chain, declared profile first.
    pub chain: Vec<String>,
    /// The `sso-session` the chain ends at.
    pub session: SsoSession,
    /// The isolated HOME.
    pub home: PathBuf,
    /// `<home>/.aws/sso/cache`, where the SDK reads the token.
    pub cache_dir: PathBuf,
    /// The session's token cache file in `cache_dir`.
    pub cache_file: PathBuf,
    /// Key mode: the inference chain, `[profile, key_profile]`.
    pub key_chain: Option<Vec<String>>,
}

/// The two variables [`super::pin_process_env`] sets.
/// Test: `super::tests::isolation_tests::the_pinned_env_names_the_isolated_files`.
pub fn pinned_env(settings: &SignInSettings) -> [(&'static str, PathBuf); 2] {
    [
        (CONFIG_ENV, settings.config_file.clone()),
        (CREDENTIALS_ENV, settings.credentials_path()),
    ]
}

/// [`check`] on the process environment and the passwd home of this uid.
pub fn check_process(settings: &SignInSettings) -> Result<Isolated, SignInError> {
    let owner = owner_home();
    check(settings, &ProcessEnv, owner.as_deref())
}

/// [`check_sign_in`] on the process environment.
pub fn check_sign_in_process(settings: &SignInSettings) -> Result<SignIn, SignInError> {
    let owner = owner_home();
    check_sign_in(settings, &ProcessEnv, owner.as_deref())
}

/// [`check_inference`] on the process environment.
pub fn check_inference_process(
    settings: &SignInSettings,
) -> Result<Option<Vec<String>>, SignInError> {
    let owner = owner_home();
    check_inference(settings, &ProcessEnv, owner.as_deref())
}

/// The sign-in half of [`Isolated`]: what the keeper and `ta aws-sign-in` use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignIn {
    /// The sign-in profile chain.
    pub chain: Vec<String>,
    /// The `sso-session` the chain ends at.
    pub session: SsoSession,
    /// The isolated HOME.
    pub home: PathBuf,
    /// `<home>/.aws/sso/cache`.
    pub cache_dir: PathBuf,
    /// The session's token cache file.
    pub cache_file: PathBuf,
}

/// Both halves: [`check_inference`], then [`check_sign_in`]; see the module doc.
///
/// Test: `super::tests::isolation_tests::the_cache_resolves_under_the_isolated_home`,
/// `super::tests::isolation_tests::the_owners_home_is_refused`,
/// `super::tests::isolation_tests::an_unpinned_or_static_key_env_is_refused`,
/// `super::tests::isolation_tests::a_wide_home_or_cache_is_refused`.
pub fn check(
    settings: &SignInSettings,
    env: &dyn EnvRead,
    owner_home: Option<&Path>,
) -> Result<Isolated, SignInError> {
    // The inference chain first, so a refusal names the inference profile.
    let key_chain = check_inference(settings, env, owner_home)?;
    let sign_in = check_sign_in(settings, env, owner_home)?;
    Ok(Isolated {
        chain: sign_in.chain,
        session: sign_in.session,
        home: sign_in.home,
        cache_dir: sign_in.cache_dir,
        cache_file: sign_in.cache_file,
        key_chain,
    })
}

/// The sign-in half: the shared env and HOME checks, the SSO profile chain in
/// the config file, and the owner-only token cache. It never opens the
/// credentials file, so trouble with the inference key cannot stop the
/// owner's sign-in or `ta aws-sign-in status`.
/// Test: `super::tests::key_tests::the_sign_in_survives_a_wide_or_missing_key`.
pub fn check_sign_in(
    settings: &SignInSettings,
    env: &dyn EnvRead,
    owner_home: Option<&Path>,
) -> Result<SignIn, SignInError> {
    let home = checked_home(settings, env, owner_home)?;
    let config = read_sections(&settings.config_file, true, false)?;
    let resolved = aws_files::resolve_allowing(
        &config,
        &aws_files::Sections::new(),
        settings.sign_in_profile(),
        settings.key_profile.as_deref(),
    )?;
    let cache_dir = cache_dir_in(&home);
    let cache_file = cache_file_in(&cache_dir, &resolved.session.name);
    // #14805: a `.aws` linked to the owner's would pass every mode check.
    refuse_cache_links(&cache_file)?;
    check_cache_dir(&cache_dir)?;
    Ok(SignIn {
        chain: resolved.chain,
        session: resolved.session,
        home,
        cache_dir,
        cache_file,
    })
}

/// The inference half: the shared env and HOME checks and the chain the SDK
/// signs Bedrock with. Key mode: the key file 0600 in a 0700 directory
/// (checked before it is read), then [`aws_files::resolve_key_chain`]; it
/// never reads the token cache, so no sign-in state stops key-mode
/// inference. Without key mode inference IS the sign-in chain, resolved over
/// both files. Returns the key chain in key mode.
/// Test: `super::tests::key_tests::inference_survives_a_broken_sign_in`.
pub fn check_inference(
    settings: &SignInSettings,
    env: &dyn EnvRead,
    owner_home: Option<&Path>,
) -> Result<Option<Vec<String>>, SignInError> {
    checked_home(settings, env, owner_home)?;
    let credentials = settings.credentials_path();
    let Some(key) = settings.key_profile.as_deref() else {
        let config = read_sections(&settings.config_file, true, false)?;
        let credentials = read_sections(&credentials, false, true)?;
        aws_files::resolve_allowing(&config, &credentials, &settings.profile, None)?;
        return Ok(None);
    };
    // The key file is checked owner-only before it is read at all.
    owner_only(&credentials, 0o177)?;
    owner_only(credentials.parent().unwrap_or(Path::new("/")), 0o077)?;
    let config = read_sections(&settings.config_file, true, false)?;
    let credentials = read_sections(&credentials, true, true)?;
    let role = settings
        .role_name
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    aws_files::resolve_key_chain(&config, &credentials, &settings.profile, key, role).map(Some)
}

/// The checks both halves share: the pinned files, no key in the
/// environment, `AWS_PROFILE`, and an owner-only HOME that is not the
/// owner's. Returns the canonical HOME.
fn checked_home(
    settings: &SignInSettings,
    env: &dyn EnvRead,
    owner_home: Option<&Path>,
) -> Result<PathBuf, SignInError> {
    for (name, want) in pinned_env(settings) {
        match env.var(name) {
            Some(value) if Path::new(&value) == want => {}
            _ => {
                return Err(SignInError::Isolation(format!(
                    "`{name}` must name the `[aws_signin]` file `{}`",
                    want.display()
                )));
            }
        }
    }
    if let Some(name) = KEY_ENVS.iter().find(|n| env.var(n).is_some()) {
        return Err(SignInError::Isolation(format!(
            "`{name}` is set; the assistants sign in and take no key from the environment"
        )));
    }
    if let Some(value) = env.var("AWS_PROFILE")
        && value != settings.profile
    {
        return Err(SignInError::Isolation(format!(
            "`AWS_PROFILE` is `{value}`, not `{}`",
            settings.profile
        )));
    }
    let home = env
        .var("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .ok_or_else(|| SignInError::Isolation("HOME is unset or not absolute".into()))?;
    let home = canonical(&home)?;
    refuse_owner_paths(settings, &home, owner_home)?;
    owner_only(&home, 0o077)?;
    Ok(home)
}

/// `<home>/.aws/sso/cache`, the SDK's token cache directory.
pub fn cache_dir_in(home: &Path) -> PathBuf {
    home.join(".aws").join("sso").join("cache")
}

/// The SDK's file for `session`: the lowercase hex SHA-1 of its name.
/// Test: `super::tests::cache_tests::the_cache_file_is_named_as_the_sdk_names_it`.
pub fn cache_file_in(cache_dir: &Path, session: &str) -> PathBuf {
    let digest = Sha1::digest(session.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    cache_dir.join(format!("{hex}.json"))
}

/// Refuse the owner's home as HOME, and AWS files in the owner's `~/.aws`.
fn refuse_owner_paths(
    settings: &SignInSettings,
    home: &Path,
    owner_home: Option<&Path>,
) -> Result<(), SignInError> {
    let Some(owner) = owner_home else {
        return Err(SignInError::Isolation(
            "the owner's home could not be read, so HOME cannot be shown to differ".into(),
        ));
    };
    let owner = canonical(owner)?;
    if home == owner {
        return Err(SignInError::Isolation(
            "HOME is the owner's home, so the SSO token cache would be the owner's \
             `~/.aws/sso/cache`; run the assistants with their isolated HOME"
                .into(),
        ));
    }
    let owner_aws = owner.join(".aws");
    for path in [settings.config_file.clone(), settings.credentials_path()] {
        let shown = canonical(&path).unwrap_or(path);
        if shown.starts_with(&owner_aws) {
            return Err(SignInError::Isolation(format!(
                "`{}` is in the owner's `~/.aws`; the assistants need their own files",
                shown.display()
            )));
        }
    }
    Ok(())
}

/// The SDK's cache path below HOME: `.aws`, `sso`, `cache`, then the file.
const CACHE_LAYOUT: [&str; 3] = ["cache", "sso", ".aws"];

/// Refuse a link at the cache file or any directory between it and HOME.
///
/// Why: #14805 — HOME is canonical and checked, but `<home>/.aws`,
/// `.aws/sso`, `.aws/sso/cache` or the file could still be a link to the
/// owner's cache, and every mode check follows a link.
/// What: `cache_file` must sit in the SDK layout ([`cache_dir_in`]); each of
/// the file and those three directories that exists must not be a link. A
/// path in another layout is refused, so nothing passes by being unusual.
/// Test: `super::tests::isolation_tests::a_linked_cache_path_is_refused_and_no_token_is_written`.
pub fn refuse_cache_links(cache_file: &Path) -> Result<(), SignInError> {
    refuse_link(cache_file)?;
    let mut dir = cache_file;
    for name in CACHE_LAYOUT {
        dir = match dir.parent() {
            Some(parent) if parent.file_name().is_some_and(|n| n == name) => parent,
            _ => {
                return Err(SignInError::Isolation(format!(
                    "`{}` is not in the SDK's `.aws/sso/cache` layout",
                    cache_file.display()
                )));
            }
        };
        refuse_link(dir)?;
    }
    Ok(())
}

/// Refuse `path` when it is a symbolic link; a missing path passes.
pub(crate) fn refuse_link(path: &Path) -> Result<(), SignInError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(SignInError::Isolation(format!(
            "`{}` is a symbolic link; the token cache must be real files",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(SignInError::io(path)(source)),
    }
}

/// The cache directory, when it exists, is 0700 and its files 0600 or less;
/// no entry is a link.
/// Test: `super::tests::isolation_tests::a_wide_home_or_cache_is_refused`.
pub fn check_cache_dir(cache_dir: &Path) -> Result<(), SignInError> {
    let entries = match std::fs::read_dir(cache_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(SignInError::io(cache_dir)(source)),
    };
    owner_only(cache_dir, 0o077)?;
    for entry in entries {
        let path = entry.map_err(SignInError::io(cache_dir))?.path();
        // #14805: a linked entry is refused before its target's mode is read.
        refuse_link(&path)?;
        owner_only(&path, 0o177)?;
    }
    Ok(())
}

/// Refuse `path` when its mode has any bit of `wider`.
pub(crate) fn owner_only(path: &Path, wider: u32) -> Result<(), SignInError> {
    let meta = std::fs::metadata(path).map_err(SignInError::io(path))?;
    refuse_wide(path, &meta, wider)
}

/// Refuse `meta` (of `path`) when its mode has any bit of `wider`.
pub(crate) fn refuse_wide(
    path: &Path,
    meta: &std::fs::Metadata,
    wider: u32,
) -> Result<(), SignInError> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = meta.permissions().mode() & 0o7777;
    if mode & wider != 0 {
        return Err(SignInError::InsecurePermissions {
            path: path.to_path_buf(),
            mode,
        });
    }
    Ok(())
}

/// The sections of `path`; a missing optional file is empty. `redact` keeps
/// only whether each value is set (the credentials file).
fn read_sections(
    path: &Path,
    required: bool,
    redact: bool,
) -> Result<aws_files::Sections, SignInError> {
    match std::fs::read_to_string(path) {
        Ok(text) if redact => Ok(aws_files::parse_redacted(&text)),
        Ok(text) => Ok(aws_files::parse(&text)),
        Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(source) => Err(SignInError::io(path)(source)),
    }
}

fn canonical(path: &Path) -> Result<PathBuf, SignInError> {
    std::fs::canonicalize(path).map_err(SignInError::io(path))
}

/// The passwd home of this process's effective uid; `None` on any failure.
///
/// Why: `HOME` is whatever the launcher set; the passwd entry is the owner's
/// real home, the one whose `~/.aws/sso/cache` must not be used.
pub fn owner_home() -> Option<PathBuf> {
    // SAFETY: geteuid(2) takes no arguments and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let mut len = 1024;
    while len <= 1 << 20 {
        let mut buf: Vec<libc::c_char> = vec![0; len];
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `entry`, `buf` and `found` are writable and outlive the call.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                entry.as_mut_ptr(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE {
            len *= 2;
            continue;
        }
        if rc != 0 || found.is_null() {
            return None;
        }
        // SAFETY: a zero return with non-null `found` points at the filled
        // `entry`, whose `pw_dir` is a NUL-terminated string inside `buf`.
        let dir = unsafe { std::ffi::CStr::from_ptr((*found).pw_dir) };
        let dir = dir.to_str().ok()?;
        return Some(PathBuf::from(dir));
    }
    None
}
