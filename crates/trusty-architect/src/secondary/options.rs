//! The guard's [`Options`] built from a process (#12599 PR 2).
//!
//! Why: `trusty-architect-secondary-guard` and the routed
//! `trusty-architect-hooks` must read the same environment and owner name.
//! What: [`Options::resolve`] and [`Options::from_process`]; kept apart from
//! `cli.rs`, which sits near the 500-SLOC cap.
//! Test: `secondary_guard_runs_on_routed_pre_tool`.

use std::path::PathBuf;

use super::cli::Options;

impl Options {
    /// Why: the guard binary and the routed hooks (#12599 PR 2) must name
    /// the same owner. What: `owner` is `owner_name` from the instance
    /// config under `checkout`, else `ARCHITECT_OWNER_NAME`, else `Owner`
    /// (an empty name counts as none). Test: `secondary_guard_runs_on_routed_pre_tool`.
    pub fn resolve(environ: Vec<(String, String)>, checkout: Option<PathBuf>) -> Self {
        let env = |k: &str| {
            environ
                .iter()
                .rev()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
        };
        // #12286: the name comes from instance config, never from this crate.
        let owner = checkout
            .as_deref()
            .and_then(|c| crate::architect_config::load(c, &env).ok())
            .map(|c| c.owner_name)
            .or_else(|| env("ARCHITECT_OWNER_NAME"))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Owner".to_owned());
        Self {
            environ,
            checkout,
            owner,
        }
    }

    /// [`Options::resolve`] over this process's environment, read lossily.
    pub fn from_process(checkout: Option<PathBuf>) -> Self {
        let environ = std::env::vars_os()
            .map(|(k, v)| {
                let text = |s: std::ffi::OsString| s.to_string_lossy().into_owned();
                (text(k), text(v))
            })
            .collect();
        Self::resolve(environ, checkout)
    }
}
