//! Building the production Architect dashboard the console mounts (#12717 PR2).
//!
//! Why: the owner ruled the dashboard is built into the console. PR1 gave
//! trusty-architect the production views; this module turns the console's
//! config into a [`Dashboard`] over them, or into the reason it could not.
//! What: [`MountConfig::from_env`] reads the Architect directory
//! ([`ENV_ARCHITECT_DIR`], which must name an existing directory) and the
//! store root ([`ENV_STORE_ROOT`], else `<dir>/local/owner-queue`). Without
//! that explicit directory nothing mounts, so no host mounts the dashboard
//! by accident: the feature is on by default (#12717 PR3d), and with
//! `ARCHITECT_PROJECT_DIR` unset `/tools/architect/` answers 404. [`build`] writes
//! the embedded page ([`PAGE_FILES`]) to a page directory, then composes PR1's
//! production dashboard (`ServeOptions::from_checkout`,
//! `LiveSources::from_checkout`, `production_views`, `Dashboard::new`) with
//! the page paths pointed at that directory. [`Mount`] is the result the
//! router serves: the dashboard, or the build error as a `503`.
//! Test: `tests/architect_dashboard_console_mount.rs`.
// #12717: PR2, mount the dashboard in the console.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tracing::{info, warn};
use trusty_architect::dashboard::serve::live_views::tailnet;
use trusty_architect::dashboard::serve::live_views::{
    EnvFn, LiveError, LiveSources, production_views,
};
use trusty_architect::dashboard::serve::{Dashboard, Prefix, PrefixError, ServeOptions};

use crate::server::AppState;

/// Env naming the Architect directory (the name trusty-mpm's
/// `architect_store` reads). The only way to mount the dashboard: no
/// default directory is consulted.
pub const ENV_ARCHITECT_DIR: &str = "ARCHITECT_PROJECT_DIR";
/// Env naming the dashboard store root (the name `tm architect dashboard` reads).
pub const ENV_STORE_ROOT: &str = "DASHBOARD_ROOT";
/// The store under an Architect directory when [`ENV_STORE_ROOT`] is unset.
pub const STORE_SUBDIR: &str = "local/owner-queue";
/// The page directory under the console data directory.
pub const PAGE_SUBDIR: &str = "architect-dashboard-page";

/// The page the console serves: the crate-local copy under
/// `src/assets/architect-dashboard/`, embedded as it is. #13390: the copy sits
/// inside the crate so the packaged `.crate` compiles with the feature; the
/// drift gate `scripts/check_architect_subproject.sh` keeps it byte-identical
/// to `python/trusty-architect/templates/dashboard/`. Each
/// entry is its path under the page directory and its bytes. `mermaid.min.js`
/// is not in the repo copy; the dashboard falls back to the Architect's own
/// `local/artifacts/owner-queue/vendor`.
pub const PAGE_FILES: [(&str, &[u8]); 5] = [
    (
        "index.html",
        include_bytes!("assets/architect-dashboard/index.html"),
    ),
    (
        "live.html",
        include_bytes!("assets/architect-dashboard/live.html"),
    ),
    (
        "tokens.css",
        include_bytes!("assets/architect-dashboard/tokens.css"),
    ),
    (
        "vendor/marked.umd.js",
        include_bytes!("assets/architect-dashboard/vendor/marked.umd.js"),
    ),
    (
        "vendor/purify.min.js",
        include_bytes!("assets/architect-dashboard/vendor/purify.min.js"),
    ),
];

/// Why the dashboard could not be built.
#[derive(Debug, thiserror::Error)]
pub enum MountError {
    /// The console data directory could not be resolved.
    #[error("console data directory: {0}")]
    DataDir(String),
    /// The embedded page could not be written to the page directory.
    #[error("write the dashboard page under {}: {1}", .0.display())]
    Page(PathBuf, std::io::Error),
    /// The console's mount paths are not a valid page prefix.
    #[error(transparent)]
    Prefix(#[from] PrefixError),
    /// PR1's production dashboard refused to build.
    #[error(transparent)]
    Live(#[from] LiveError),
}

/// Where the dashboard's Architect directory and store are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountConfig {
    /// The Architect directory (`local/architect.json`, `local/rig.json`, ...).
    pub checkout: PathBuf,
    /// The dashboard store root.
    pub store_root: PathBuf,
}

impl MountConfig {
    /// The config `env` names, or `None` unless [`ENV_ARCHITECT_DIR`] names
    /// an existing directory. Reads the filesystem.
    /// Test: `config_needs_the_architect_dir`,
    /// `home_architect_dir_without_env_does_not_mount`.
    // #12717: explicit config only (Architect ruling D1); no HOME default.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Option<Self> {
        let set = |k: &str| env(k).filter(|v| !v.trim().is_empty());
        let checkout = PathBuf::from(set(ENV_ARCHITECT_DIR)?);
        if !checkout.is_dir() {
            return None;
        }
        let store_root =
            set(ENV_STORE_ROOT).map_or_else(|| checkout.join(STORE_SUBDIR), PathBuf::from);
        Some(Self {
            checkout,
            store_root,
        })
    }
}

/// Write [`PAGE_FILES`] under `dir`, each file only when its bytes differ,
/// through a temp file and a rename, so a reader never sees half a page.
///
/// # Errors
/// Any create, write or rename failure.
pub fn write_page(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir.join("vendor"))?;
    for (rel, bytes) in PAGE_FILES {
        let path = dir.join(rel);
        if std::fs::read(&path).is_ok_and(|have| have == bytes) {
            continue;
        }
        let tmp = dir.join(format!(".{}.tmp", rel.replace('/', "_")));
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(())
}

/// The production dashboard over `cfg`, serving the embedded page from
/// `page_dir`; `port` is the page's origin port. Blocking: run it off the
/// async executor.
///
/// Why: PR1's `production()` serves the page in the Architect directory;
/// the console serves the repo copy it embeds, so the composition is
/// repeated here with the page paths moved.
/// What: [`write_page`], then `ServeOptions::from_checkout` with `page`,
/// `live_page`, `static_dir` and `vendor_dir` pointed at `page_dir`, then
/// `LiveSources::from_checkout`, `production_views` and `Dashboard::new`.
/// Test: `mounted_console_serves_the_repo_page_and_the_store_decisions`,
/// `failed_build_is_a_503_with_a_body`.
///
/// # Errors
/// [`MountError::Page`] when the page cannot be written; [`MountError::Live`]
/// for a missing store root or Architect page, an unusable
/// `local/architect.json` or `local/rig.json`, or a store that cannot open.
pub fn build(
    cfg: &MountConfig,
    page_dir: &Path,
    port: u16,
    env: EnvFn,
) -> Result<Dashboard, MountError> {
    build_named(cfg, page_dir, port, env, Vec::new())
}

/// [`build`] with the tailnet guard names `tailnet_names`, and the page
/// served under the console prefix ([`super::UI_PREFIX`], [`super::API_PREFIX`]).
///
/// Why: #12717 PR3a-1: the page asks for absolute paths the console only
/// routes below its prefixes, and the tailnet `Origin` must be admitted as
/// the Python server decided it. [`tailnet::names`] looks the names up; a
/// caller that must not run a CLI (the tests) passes fixture names.
/// What: [`build`]'s composition, then `opts.tailnet_names` and
/// [`Dashboard::with_prefix`].
/// Test: `mounted_console_serves_the_prefix_adapted_page`,
/// `tailnet_names_reach_config_json`.
///
/// # Errors
/// As [`build`].
pub fn build_named(
    cfg: &MountConfig,
    page_dir: &Path,
    port: u16,
    env: EnvFn,
    tailnet_names: Vec<String>,
) -> Result<Dashboard, MountError> {
    write_page(page_dir).map_err(|e| MountError::Page(page_dir.to_path_buf(), e))?;
    let mut opts = ServeOptions::from_checkout(&cfg.checkout, &cfg.store_root, port, &*env)?;
    opts.page = page_dir.join("index.html");
    opts.live_page = page_dir.join("live.html");
    opts.static_dir = page_dir.to_path_buf();
    opts.vendor_dir = page_dir.join("vendor");
    // #12717: PR3a-1, the tailnet Origin is admitted as the Python decided.
    opts.tailnet_names = tailnet_names;
    let prefix = Prefix::new(super::UI_PREFIX, super::API_PREFIX)?;
    let src = LiveSources::from_checkout(&opts, &cfg.checkout, env)?;
    let views = production_views(&opts, src)?;
    let dash = Dashboard::new(opts, views).map_err(|e| MountError::Live(LiveError::from(e)))?;
    Ok(dash.with_prefix(prefix))
}

/// What the console serves at the dashboard paths once configured.
#[derive(Clone)]
pub enum Mount {
    /// The dashboard answers every request.
    Ready(Arc<Dashboard>),
    /// The build failed: every request is a `503` naming this reason.
    Unavailable(Arc<str>),
}

impl From<Result<Dashboard, MountError>> for Mount {
    /// A built dashboard, or its error logged once and kept as the `503` reason.
    fn from(built: Result<Dashboard, MountError>) -> Self {
        match built {
            Ok(dash) => Self::Ready(Arc::new(dash)),
            Err(e) => {
                warn!(error = %e, "architect dashboard: build failed; its routes answer 503");
                Self::Unavailable(Arc::from(e.to_string()))
            }
        }
    }
}

/// The mount the process environment configures, built on a blocking
/// thread; `None` when it configures none.
///
/// Why: `run_serve` must not block the executor, and a failed build must
/// leave the console serving (the routes answer `503`).
/// What: [`MountConfig::from_env`] over `std::env`; then the page directory
/// [`PAGE_SUBDIR`] under the console data directory and [`build`]. A failed
/// task is an `Unavailable` mount.
/// Test: the `from_env` and `build` halves are covered by
/// `config_needs_the_architect_dir` and
/// `mounted_console_serves_the_repo_page_and_the_store_decisions`.
pub async fn from_process_env(port: u16) -> Option<Mount> {
    let task = tokio::task::spawn_blocking(move || {
        let env: EnvFn = Arc::new(|k: &str| std::env::var(k).ok());
        let Some(cfg) = MountConfig::from_env(&*env) else {
            info!(
                "architect dashboard: {ENV_ARCHITECT_DIR} does not name a directory; not mounted"
            );
            return None;
        };
        let built = trusty_common::resolve_data_dir("trusty-console")
            .map_err(|e| MountError::DataDir(e.to_string()))
            .and_then(|dir| {
                let names = tailnet::names(&[], &env);
                build_named(&cfg, &dir.join(PAGE_SUBDIR), port, env, names)
            });
        if built.is_ok() {
            info!(checkout = %cfg.checkout.display(), "architect dashboard: mounted at /tools/architect/");
        }
        Some(Mount::from(built))
    });
    match task.await {
        Ok(mount) => mount,
        Err(e) => {
            warn!(error = %e, "architect dashboard: the build task failed");
            Some(Mount::Unavailable(Arc::from(
                "the dashboard build task failed",
            )))
        }
    }
}

impl AppState {
    /// Serve `mount` at the dashboard paths (#12717 PR2).
    pub fn with_architect_dashboard(mut self, mount: Mount) -> Self {
        self.architect_dashboard = Some(mount);
        self
    }

    /// The configured dashboard mount; `None` serves its paths `404`.
    pub fn architect_dashboard(&self) -> Option<&Mount> {
        self.architect_dashboard.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::{MountConfig, PAGE_FILES, write_page};
    use std::path::PathBuf;

    /// An env over `pairs`; every other variable unset.
    fn env_of(pairs: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
        move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
    }

    /// Only an `ARCHITECT_PROJECT_DIR` naming an existing directory mounts;
    /// the store defaults under it unless `DASHBOARD_ROOT` names one.
    #[test]
    fn config_needs_the_architect_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let arch = tmp.path().to_string_lossy().into_owned();
        let missing = tmp.path().join("missing").to_string_lossy().into_owned();
        for unmounted in [
            env_of(vec![]),
            env_of(vec![("ARCHITECT_PROJECT_DIR", " ".into())]),
            env_of(vec![("ARCHITECT_PROJECT_DIR", missing)]),
            env_of(vec![("DASHBOARD_ROOT", "/s".into())]),
        ] {
            assert_eq!(MountConfig::from_env(&unmounted), None);
        }
        let cfg = MountConfig::from_env(&env_of(vec![("ARCHITECT_PROJECT_DIR", arch.clone())]))
            .expect("configured");
        assert_eq!(cfg.checkout, tmp.path());
        assert_eq!(cfg.store_root, tmp.path().join("local/owner-queue"));
        let both = env_of(vec![
            ("ARCHITECT_PROJECT_DIR", arch),
            ("DASHBOARD_ROOT", "/s".into()),
        ]);
        let cfg = MountConfig::from_env(&both).expect("configured");
        assert_eq!(cfg.store_root, PathBuf::from("/s"));
    }

    /// #12717 D1: a HOME holding `trusty-mpm-projects/architect`, with no
    /// `ARCHITECT_PROJECT_DIR`, does not mount.
    #[test]
    fn home_architect_dir_without_env_does_not_mount() {
        let home = tempfile::tempdir().expect("tempdir");
        // #12717: the retired default this test proves is ignored.
        let arch = home.path().join("trusty-mpm-projects/architect"); // path-literal: allow
        std::fs::create_dir_all(arch.join("local/owner-queue")).expect("mkdir");
        let env = env_of(vec![("HOME", home.path().to_string_lossy().into_owned())]);
        assert_eq!(MountConfig::from_env(&env), None);
    }

    /// The written page is the embedded repo copy, byte for byte, and a
    /// second write over a changed file restores it.
    #[test]
    fn write_page_writes_the_embedded_copy() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_page(dir.path()).expect("write");
        std::fs::write(dir.path().join("index.html"), b"stale").expect("stale");
        write_page(dir.path()).expect("rewrite");
        for (rel, bytes) in PAGE_FILES {
            assert_eq!(
                std::fs::read(dir.path().join(rel)).expect(rel),
                bytes,
                "{rel}"
            );
        }
    }
}
