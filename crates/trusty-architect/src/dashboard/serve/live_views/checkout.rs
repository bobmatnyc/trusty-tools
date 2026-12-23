//! The production options and sources, read from an Architect checkout.
//!
//! Why: [`ServeOptions`] and [`LiveSources`] have no defaults; the Python
//! server derived every path from `ds.REPO` (its own checkout) and
//! `local/architect.json`. The console mount needs the same values without
//! the Python (#12717).
//! What: [`ServeOptions::from_checkout`] fills the 22 fields as
//! `dashboard-serve.py` `main()` does for architect mode on the live port;
//! [`LiveSources::from_checkout`] fills the view inputs; [`load_projects`]
//! is `dashboard_docs.load_projects`; [`StoreDocs`] is the store as the
//! views read it. A missing store root or page is a [`LiveError`], as is an
//! unusable `local/architect.json` or `local/rig.json`.
//! Departures: the tailnet guard names are empty (the console's listener
//! guards `Host`; the tailscale lookup is not ported); a malformed
//! `local/architect.json` fails the build where the script fell back to
//! defaults; a project file that is not UTF-8 is skipped where the script raised.
//! Test: `from_checkout_refuses_a_missing_store_root`,
//! `from_checkout_fills_the_architect_paths`,
//! `load_projects_reads_root_lines_and_roots_json` (tests.rs).
// #12717: PR1.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::{EnvFn, LiveError, LiveSources};
use crate::build::GhDirs;
use crate::clock::SystemClock;
use crate::dashboard::serve::{ServeError, ServeOptions};
use crate::dashboard::store::py::{PyStore, default_format};
use crate::dashboard::views::{ViewsError, il, pane, projects, viz};
use crate::pyjson_load::PyValue;

/// `dashboard_docs.ARCHITECT`.
const ARCHITECT: &str = "architect";
/// Characters of a project file searched for its root line (`f.read(20000)`).
const ROOT_SCAN: usize = 20_000;

/// `ROOT_LINE.search(text)`: the path of the first `- Root: `/abs`` line.
fn root_line(text: &str) -> Option<&str> {
    text.split('\n').find_map(|line| {
        let rest = line.strip_prefix("- Root")?;
        let rest = rest.strip_prefix(':').unwrap_or(rest);
        let spaced = rest.trim_start_matches(' ');
        if spaced.len() == rest.len() {
            return None; // `" +"`: at least one space
        }
        let body = spaced.strip_prefix('`')?;
        let end = body.find('`')?;
        let path = &body[..end];
        (path.len() > 1 && path.starts_with('/')).then_some(path)
    })
}

/// Why: the doc reader's project allowlist, re-read per request.
/// What: `dashboard_docs.load_projects(repo)`: `repo` as `architect`, then
/// the first root line of each `local/projects/<name>.md` (sorted; a name
/// already present is kept), then `local/projects/roots.json` (string pairs
/// only; it overrides). A name holding `/` or `\`, or a root that is not a
/// directory, is dropped; roots are real paths.
/// Test: `load_projects_reads_root_lines_and_roots_json`.
pub fn load_projects(repo: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, String)> = vec![(ARCHITECT.into(), repo.to_string_lossy().into())];
    let put = |out: &mut Vec<(String, String)>, k: String, v: String, over: bool| match out
        .iter_mut()
        .find(|(n, _)| *n == k)
    {
        Some(slot) if over => slot.1 = v,
        Some(_) => {}
        None => out.push((k, v)),
    };
    let pdir = repo.join("local").join("projects");
    let mut names: Vec<String> = std::fs::read_dir(&pdir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    for name in names {
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(pdir.join(&name)) else {
            continue;
        };
        let head: String = text.chars().take(ROOT_SCAN).collect();
        if let Some(root) = root_line(&head) {
            put(&mut out, stem.to_owned(), root.to_owned(), false);
        }
    }
    let roots = pdir.join("roots.json").to_string_lossy().into_owned();
    if let Ok(PyValue::Dict(extra)) = crate::dashboard::views::load_json(&roots) {
        for (k, v) in extra {
            if let PyValue::Str(v) = v {
                put(&mut out, k, v, true);
            }
        }
    }
    out.into_iter()
        .filter(|(k, v)| !k.is_empty() && !k.contains(['/', '\\']) && Path::new(v).is_dir())
        .filter_map(|(k, v)| std::fs::canonicalize(&v).ok().map(|p| (k, p)))
        .collect()
}

/// Why: the views read the store as `{id, version, data}` documents.
/// What: [`viz::DocStore`] over the server's store: `list_docs(coll)`
/// dumped as Python's `json.dumps` and read back; a store error is the
/// error text (the views read it as an empty collection).
/// Test: `live_views_match_the_view_goldens_through_the_on_disk_store`.
pub struct StoreDocs(Arc<PyStore>);

impl StoreDocs {
    /// Opens the store `opts` names.
    ///
    /// # Errors
    /// The store cannot open.
    pub fn open(opts: &ServeOptions) -> Result<Self, ServeError> {
        Ok(Self(Arc::new(crate::dashboard::serve::api::open_store(
            opts,
        )?)))
    }
}

impl viz::DocStore for StoreDocs {
    fn list_docs(&self, coll: &str) -> Result<Vec<Value>, String> {
        let docs = self
            .0
            .list_docs(&PyValue::Str(coll.to_owned()), None, None, false, None)
            .map_err(|e| e.to_string())?;
        docs.into_iter()
            .map(|d| {
                let v = PyValue::Dict(vec![
                    ("id".into(), PyValue::Str(d.id)),
                    ("version".into(), PyValue::Int(d.version)),
                    ("data".into(), d.data),
                ]);
                serde_json::from_str(&crate::pyval::dumps(&v, None, true))
                    .map_err(|e| format!("{coll}: {e}"))
            })
            .collect()
    }
}

fn config_pairs(checkout: &Path) -> Vec<(String, String)> {
    let briefs_abs = format!("{}/", checkout.join("local").join("briefs").display());
    [
        ("mode", "architect"),
        ("title", "Architect Dashboard"),
        ("briefs_base", ""),
        ("storage_key", "architect-dashboard"),
        ("briefs_abs", briefs_abs.as_str()),
        ("tailnet", ""),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

impl ServeOptions {
    /// Why: the console mount builds the dashboard from a checkout, not argv.
    /// What: `main()` for architect mode on the live port: the page,
    /// templates, vendor and `local/*` paths under `checkout`, the store at
    /// `store_root` (format `DASHBOARD_FORMAT`, else `dir`), `port` as the
    /// page's origin port, the owner name and Claude projects dir from
    /// `local/architect.json`, the viz cache under `local/cache/viz`, the
    /// system clocks and the bounded tmux probe.
    /// Test: `from_checkout_refuses_a_missing_store_root`,
    /// `from_checkout_fills_the_architect_paths`.
    ///
    /// # Errors
    /// [`LiveError::MissingStoreRoot`], [`LiveError::MissingPage`], an
    /// unusable `local/architect.json`, or a bad `DASHBOARD_FORMAT`.
    pub fn from_checkout(
        checkout: &Path,
        store_root: &Path,
        port: u16,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, LiveError> {
        if !store_root.is_dir() {
            return Err(LiveError::MissingStoreRoot(store_root.to_path_buf()));
        }
        let tpl = checkout.join("templates").join("dashboard");
        let page = tpl.join("index.html");
        if !page.is_file() {
            return Err(LiveError::MissingPage(page));
        }
        let store_format = default_format(env)
            .map_err(|e| ServeError::Store(e.to_string()))?
            .name()
            .to_owned();
        let cfg = crate::architect_config::load(checkout, env)?;
        let local = checkout.join("local");
        let repo = checkout.to_path_buf();
        let owner = if cfg.owner_name.is_empty() {
            "the owner".to_owned()
        } else {
            cfg.owner_name.clone()
        };
        Ok(Self {
            port,
            store_root: store_root.to_path_buf(),
            store_format,
            schema_dir: checkout.join("schemas").join("dashboard"),
            page,
            live_page: tpl.join("live.html"),
            static_dir: tpl.clone(),
            vendor_dir: tpl.join("vendor"),
            vendor_fallback: Some(local.join("artifacts").join("owner-queue").join("vendor")),
            briefs: local.join("briefs"),
            ledger: local.join("usage").join("ledger.jsonl"),
            nav_file: local.join("il-dashboards.json"),
            inbox: checkout.join("inbox"),
            config: config_pairs(checkout),
            projects: Arc::new(move || load_projects(&repo)),
            tailnet_names: Vec::new(),
            owner_fallback: owner,
            viz_cache_dir: Some(local.join("cache").join("viz")),
            media_ttl: Duration::from_secs(30),
            clock: Arc::new(SystemClock),
            claude_projects: Path::new(&cfg.claude_config_dir).join("projects"),
            tmux: Arc::new(|| {
                crate::dashboard::harness::tmux_sessions(&crate::dashboard::harness::tmux_live)
            }),
            harness_clock: Arc::new(SystemClock),
        })
    }
}

/// A lifecycle or registry error as the view's exception.
fn views_err(e: crate::lifecycle::LifecycleError) -> ViewsError {
    ViewsError {
        class: e.kind,
        message: e.msg,
    }
}

impl LiveSources {
    /// Why: the production view inputs, from the same checkout as `opts`.
    /// What: the IL, schedule, `tasks.db`, token file and lifecycle state
    /// under `checkout/local`; the projects root and briefs archive from
    /// `local/architect.json`; the gh config dirs from `local/rig.json`;
    /// tm's root (`TRUSTY_MPM_ROOT`, else `~/.trusty-mpm`); the store
    /// `opts` names; the system tmux runners and clock; `env`; the project
    /// lifecycle context ([`lifecycle_ctx`]).
    /// Test: `from_checkout_fills_the_architect_paths`.
    ///
    /// # Errors
    /// An unusable `local/architect.json` or `local/rig.json`, or a store
    /// that cannot open.
    pub fn from_checkout(
        opts: &ServeOptions,
        checkout: &Path,
        env: EnvFn,
    ) -> Result<Self, LiveError> {
        let e: &dyn Fn(&str) -> Option<String> = &*env;
        let cfg = crate::architect_config::load(checkout, e)?;
        let archive = crate::architect_config::briefs_archive_root(checkout, e)?;
        let rig = crate::architect_config::load_rig(checkout, e)?;
        let local = checkout.join("local");
        let mpm_root = crate::lifecycle::registry::mpm_root(e);
        let reg_root = mpm_root.clone();
        let state = local
            .join("project-lifecycle.json")
            .to_string_lossy()
            .into_owned();
        let lifecycle_ctx = lifecycle_ctx(checkout, e("HOME"), rig.gh_config_dirs.clone());
        let gh_dirs = GhDirs {
            default: rig.gh_config_dir_default.clone(),
            by_owner: rig.gh_config_dirs.clone().into_iter().collect(),
        };
        let archive_root = if archive.is_empty() {
            local.join("briefs-archive").to_string_lossy().into_owned()
        } else {
            archive
        };
        Ok(Self {
            architect_root: checkout.to_path_buf(),
            il_schedule: local.join("il-schedule.json"),
            architect_il: local.join("il"),
            architect_session: il::architect_session(e),
            tasks_db: local.join("cache").join("tasks.db"),
            repos_root: PathBuf::from(&cfg.projects_root),
            token_file: local.join("usage").join("token-hourly.jsonl"),
            archive_root,
            mpm_root: PathBuf::from(&mpm_root),
            home: e("HOME").unwrap_or_default(),
            docs: Arc::new(StoreDocs::open(opts)?),
            registry: Arc::new(move || {
                crate::lifecycle::registry::registered_projects(&reg_root)
                    .map(|(rows, _notes)| rows)
                    .map_err(views_err)
            }),
            lifecycle: Arc::new(move || {
                crate::lifecycle::load_state(&state)
                    .map(|m| m.into_iter().collect())
                    .map_err(views_err)
            }),
            pane_tmux: Arc::new(pane::system_tmux),
            projects_tmux: Arc::new(projects::system_tmux),
            clock: Arc::new(SystemClock),
            build: build_sources(&cfg.owner_name, &rig, gh_dirs.clone(), e),
            gh_dirs,
            key_runner: super::keynames::system_runner(Arc::clone(&env)),
            lifecycle_ctx,
            cli: super::cliprof::CliSources::from_checkout(checkout, &cfg.projects_root, &env),
            env,
        })
    }
}

/// Why: the Build view's rig names come from the instance config, never a
/// constant (#12277; #12717 PR3a-2).
/// What: the owner label is `owner_name`; the gate host is `runner_name`
/// (matched lower-cased); the priority repos, gh config dirs and the runner
/// job log (`~` expanded; unset reads no job lines) from the rig; the
/// system gh and the 5 s bounded tmux/git runner.
/// Test: `from_checkout_reads_the_build_rig`.
fn build_sources(
    owner: &str,
    rig: &crate::architect_config::Rig,
    gh_dirs: GhDirs,
    e: &dyn Fn(&str) -> Option<String>,
) -> super::BuildSources {
    use crate::build::refresh::{RefreshRig, SystemGh, system_run};
    let home = e("HOME");
    let log = &rig.runner_jobs_log;
    super::BuildSources {
        rig: crate::build::BuildRig {
            owner_label: owner.to_owned(),
            runner_host: rig.runner_name.clone(),
            runner_match: rig.runner_name.to_lowercase(),
        },
        refresh: RefreshRig {
            priority: rig.priority_repos.clone(),
            gh_dirs,
        },
        jobs_log: (!log.is_empty())
            .then(|| PathBuf::from(crate::architect_config::expand_home(log, home.as_deref()))),
        gh: Arc::new(SystemGh),
        run: Arc::new(system_run),
    }
}

/// Why: the dashboard's lifecycle runs must use the context the standalone
/// `trusty-architect-project-lifecycle` binary builds, so the CLI and the
/// page change the same files (#12717 PR3b, Architect ruling).
/// What: per call, [`SystemPorts`](crate::lifecycle::SystemPorts) over the
/// process environment and the rig's `gh_config_dirs`; archives under
/// `~/trusty-mpm-projects/archives`, memory copies under
/// `~/.trusty-memory/archives`, the state and ledger in `checkout/local`.
/// Test: `from_checkout_builds_the_lifecycle_context`.
fn lifecycle_ctx(
    checkout: &Path,
    home: Option<String>,
    gh: std::collections::BTreeMap<String, String>,
) -> crate::lifecycle::dashboard::CtxFactory {
    let home = home.unwrap_or_default();
    let local = checkout.join("local");
    let archives = format!("{home}/trusty-mpm-projects/archives"); // path-literal: allow (#11821; #12287 Python parity)
    let memory = format!("{home}/.trusty-memory/archives");
    let state = local
        .join("project-lifecycle.json")
        .to_string_lossy()
        .into_owned();
    let ledger = local
        .join("project-lifecycle.jsonl")
        .to_string_lossy()
        .into_owned();
    Arc::new(move || {
        let environ: Vec<(String, String)> = std::env::vars_os()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let ports = crate::lifecycle::SystemPorts::new(environ, gh.clone());
        crate::lifecycle::Ctx::new(Box::new(ports), &archives, &memory, &state, &ledger)
    })
}
