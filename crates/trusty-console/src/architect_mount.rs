//! Building the production Architect dashboard the console mounts (#12717 PR2).
//!
//! Why: the owner ruled the dashboard is built into the console. PR1 gave
//! trusty-architect the production views; this module turns the console's
//! config into a [`Dashboard`] over them, or into the reason it could not.
//! What: [`MountConfig::from_env`] reads the Architect directory
//! ([`ENV_ARCHITECT_DIR`], else [`DEFAULT_ARCHITECT_DIR`] under `HOME` when
//! it exists) and the store root ([`ENV_STORE_ROOT`], else
//! `<dir>/local/owner-queue`); no Architect directory means no mount. [`build`] writes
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
use trusty_architect::dashboard::serve::live_views::{
    EnvFn, LiveError, LiveSources, production_views,
};
use trusty_architect::dashboard::serve::{Dashboard, ServeOptions};

use crate::server::AppState;

/// Env naming the Architect directory (the name trusty-mpm's
/// `architect_store` reads).
pub const ENV_ARCHITECT_DIR: &str = "ARCHITECT_PROJECT_DIR";
/// The Architect directory under `HOME` when [`ENV_ARCHITECT_DIR`] is unset
/// (trusty-mpm's `DEFAULT_ARCHITECT_DIR`).
pub const DEFAULT_ARCHITECT_DIR: &str = "trusty-mpm-projects/architect";
/// Env naming the dashboard store root (the name `tm architect dashboard` reads).
pub const ENV_STORE_ROOT: &str = "DASHBOARD_ROOT";
/// The store under an Architect directory when [`ENV_STORE_ROOT`] is unset.
pub const STORE_SUBDIR: &str = "local/owner-queue";
/// The page directory under the console data directory.
pub const PAGE_SUBDIR: &str = "architect-dashboard-page";

/// The page the console serves: the repo copy under
/// `python/trusty-architect/templates/dashboard/`, embedded as it is. Each
/// entry is its path under the page directory and its bytes. `mermaid.min.js`
/// is not in the repo copy; the dashboard falls back to the Architect's own
/// `local/artifacts/owner-queue/vendor`.
pub const PAGE_FILES: [(&str, &[u8]); 5] = [
    (
        "index.html",
        include_bytes!("../../../python/trusty-architect/templates/dashboard/index.html"),
    ),
    (
        "live.html",
        include_bytes!("../../../python/trusty-architect/templates/dashboard/live.html"),
    ),
    (
        "tokens.css",
        include_bytes!("../../../python/trusty-architect/templates/dashboard/tokens.css"),
    ),
    (
        "vendor/marked.umd.js",
        include_bytes!("../../../python/trusty-architect/templates/dashboard/vendor/marked.umd.js"),
    ),
    (
        "vendor/purify.min.js",
        include_bytes!("../../../python/trusty-architect/templates/dashboard/vendor/purify.min.js"),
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
    /// The config `env` names: the Architect directory is
    /// [`ENV_ARCHITECT_DIR`], else [`DEFAULT_ARCHITECT_DIR`] under `HOME` when
    /// that is a directory; `None` when neither. Reads the filesystem.
    /// Test: `config_needs_the_architect_dir`.
    pub fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Option<Self> {
        let set = |k: &str| env(k).filter(|v| !v.trim().is_empty());
        let checkout = match set(ENV_ARCHITECT_DIR) {
            Some(dir) => PathBuf::from(dir),
            None => Some(PathBuf::from(set("HOME")?).join(DEFAULT_ARCHITECT_DIR))
                .filter(|d| d.is_dir())?,
        };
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
    write_page(page_dir).map_err(|e| MountError::Page(page_dir.to_path_buf(), e))?;
    let mut opts = ServeOptions::from_checkout(&cfg.checkout, &cfg.store_root, port, &*env)?;
    opts.page = page_dir.join("index.html");
    opts.live_page = page_dir.join("live.html");
    opts.static_dir = page_dir.to_path_buf();
    opts.vendor_dir = page_dir.join("vendor");
    let src = LiveSources::from_checkout(&opts, &cfg.checkout, env)?;
    let views = production_views(&opts, src)?;
    Dashboard::new(opts, views).map_err(|e| MountError::Live(LiveError::from(e)))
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
                "architect dashboard: no {ENV_ARCHITECT_DIR} and no ~/{DEFAULT_ARCHITECT_DIR}; not mounted"
            );
            return None;
        };
        let built = trusty_common::resolve_data_dir("trusty-console")
            .map_err(|e| MountError::DataDir(e.to_string()))
            .and_then(|dir| build(&cfg, &dir.join(PAGE_SUBDIR), port, env));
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

    /// No Architect directory, no mount; the store defaults under it.
    #[test]
    fn config_needs_the_architect_dir() {
        assert_eq!(MountConfig::from_env(&|_| None), None);
        assert_eq!(
            MountConfig::from_env(&|k| (k == "ARCHITECT_PROJECT_DIR").then(|| " ".into())),
            None
        );
        let only_store = |k: &str| (k == "DASHBOARD_ROOT").then(|| "/s".to_owned());
        assert_eq!(MountConfig::from_env(&only_store), None);
        let dir = |k: &str| (k == "ARCHITECT_PROJECT_DIR").then(|| "/a".to_owned());
        let cfg = MountConfig::from_env(&dir).expect("configured");
        assert_eq!(cfg.store_root, PathBuf::from("/a/local/owner-queue"));
        let both = |k: &str| match k {
            "ARCHITECT_PROJECT_DIR" => Some("/a".to_owned()),
            "DASHBOARD_ROOT" => Some("/s".to_owned()),
            _ => None,
        };
        let cfg = MountConfig::from_env(&both).expect("configured");
        assert_eq!(cfg.checkout, PathBuf::from("/a"));
        assert_eq!(cfg.store_root, PathBuf::from("/s"));
        // The default directory counts only when it exists.
        let home = tempfile::tempdir().expect("tempdir");
        let home_s = home.path().to_string_lossy().into_owned();
        let env_home = |k: &str| (k == "HOME").then(|| home_s.clone());
        assert_eq!(MountConfig::from_env(&env_home), None);
        let arch = home.path().join("trusty-mpm-projects/architect");
        std::fs::create_dir_all(&arch).expect("mkdir");
        let cfg = MountConfig::from_env(&env_home).expect("default dir");
        assert_eq!(cfg.checkout, arch);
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
