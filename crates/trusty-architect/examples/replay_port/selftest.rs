//! The `replay_port` mirror of the runtime_selftest driver (#12087).
//!
//! Why: the recordings run the frozen script through
//! `tests/fixtures/replay/runtime_selftest/driver.py`, which builds what a
//! text recording cannot hold: file ages, exec bits, a SQLite file and a
//! dashboard port.
//! What: [`run`] reads the same `case.json`, builds the same things in the
//! working directory, and runs the port on the frozen clock with this
//! example as every ported child ([`datg`], `dashboard-db`, [`sync`]), so
//! the children stamp the stores at the recorded instant too. #13850: the
//! canary refuses a root that holds the live stores, and the script wrote the
//! sandbox's own; so the canary root is a directory beside the sandbox,
//! seeded from the sandbox's stores and copied back over them after the run
//! ([`CANARY_STORES`]), and the recorded writes compare as the script made them.
//! Test: `runtime_selftest_recordings_replay_clean_against_the_port`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use trusty_architect::runtime_selftest::{Commands, Limits, Options, run as selftest};
use trusty_architect::writers::Outcome;
use trusty_architect::{Clock, FakeClock, il, ilsync};

use super::drivers::out;
use super::tasks_w3d::build_db;
use super::test_support::serve;

/// The made-up ledger code of the recordings (`PREFIX` in `shim.py`).
const PREFIX: &str = "zq-";

/// #13850: the stores the canary writes, relative to a checkout.
const CANARY_STORES: [&str; 4] = [
    "local/il",
    "local/owner-queue",
    "local/owner-queue-archive",
    "local/ilio",
];

/// `from` copied to `to`, a tree at a time; symlinks are not followed.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    let kind = std::fs::symlink_metadata(from)?.file_type();
    if kind.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if kind.is_symlink() {
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

/// Each of [`CANARY_STORES`] that `from` has, in place of `to`'s.
fn mirror_stores(from: &Path, to: &Path) -> std::io::Result<()> {
    for rel in CANARY_STORES {
        let (src, dst) = (from.join(rel), to.join(rel));
        if std::fs::symlink_metadata(&dst).is_ok() {
            std::fs::remove_dir_all(&dst)?;
        }
        if std::fs::symlink_metadata(&src).is_ok() {
            copy_tree(&src, &dst)?;
        }
    }
    Ok(())
}

/// `case.json` (see `driver.py`).
#[derive(Deserialize)]
struct Case {
    #[serde(default)]
    ages: BTreeMap<String, u64>,
    #[serde(default)]
    exec: Vec<String>,
    #[serde(default)]
    http: Option<BTreeMap<String, String>>,
}

/// Builds what `case.json` names; returns the dashboard's address.
fn prepare(root: &Path, at: u64) -> Result<SocketAddr, String> {
    let text =
        std::fs::read_to_string(root.join("case.json")).map_err(|e| format!("case.json: {e}"))?;
    let case: Case = serde_json::from_str(&text).map_err(|e| format!("case.json: {e}"))?;
    for (rel, age) in &case.ages {
        let when = SystemTime::UNIX_EPOCH + Duration::from_secs(at.saturating_sub(*age));
        std::fs::File::open(root.join(rel))
            .and_then(|f| f.set_modified(when))
            .map_err(|e| format!("{rel}: {e}"))?;
    }
    for rel in &case.exec {
        std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{rel}: {e}"))?;
    }
    let cache = root.join("local/cache");
    if cache.join("tasks.sql").exists() {
        build_db(&cache.join("tasks.db"), &cache.join("tasks.sql"))?;
    }
    serve(case.http).map_err(|e| format!("http: {e}"))
}

/// Why: one replay of a runtime_selftest recording (see the module doc).
/// What: the port's command line with `--canary-root <cwd>` in front.
pub fn run(rest: &[String], at: f64) -> Outcome {
    let fail = |e: String| out(String::new(), format!("replay_port: {e}\n"), 2);
    let (root, me) = match (std::env::current_dir(), std::env::current_exe()) {
        (Ok(r), Ok(e)) => (r, e.to_string_lossy().into_owned()),
        _ => return fail("no working directory or program path".into()),
    };
    let port = |name: &str| vec![me.clone(), name.to_owned()];
    // The stand-in ilio.py and the sync child find the two stores' commands here.
    // SAFETY: nothing else runs yet; `prepare` below starts the first thread.
    unsafe {
        std::env::set_var("DATG_CMD", port("datg").join(" "));
        std::env::set_var("DASHBOARD_DB_CMD", port("dashboard-db").join(" "));
    }
    let http = match prepare(&root, at as u64) {
        Ok(a) => a,
        Err(e) => return fail(e),
    };
    let env = |k: &str| std::env::var(k).ok();
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned());
    let canary = root.with_file_name(format!("{}-canary", name.unwrap_or_default()));
    if let Err(e) = std::fs::create_dir(&canary).and_then(|()| mirror_stores(&root, &canary)) {
        return fail(format!("canary root {}: {e}", canary.display()));
    }
    let mut args = vec![
        "--canary-root".to_owned(),
        canary.to_string_lossy().into_owned(),
    ];
    args.extend(rest.iter().cloned());
    let done = selftest(
        &args,
        &Options {
            checkout: &root,
            env: &env,
            clock: &FakeClock::new(at),
            commands: Commands {
                datg: port("datg"),
                dashboard_db: port("dashboard-db"),
                sync: port("il_dashboard_sync"),
                python: "python3".to_owned(),
                ps: ["ps", "-axo", "command"].map(str::to_owned).to_vec(),
            },
            http,
            limits: Limits::default(),
            prefix: PREFIX,
        },
    );
    let back = mirror_stores(&canary, &root);
    let _ = std::fs::remove_dir_all(&canary);
    if let Err(e) = back {
        return fail(format!("canary stores back to the sandbox: {e}"));
    }
    let cache = root.join("local/cache");
    if cache.join("tasks.sql").exists() {
        // The database is built for the run, as in the driver.
        let _ = std::fs::remove_file(cache.join("tasks.db"));
    }
    done
}

/// `datg.py` on the recorded instant, as `trusty-architect-il datg` runs it.
pub fn datg(rest: &[String], clock: &dyn Clock) -> Outcome {
    let mut args = vec!["datg".to_owned()];
    args.extend(rest.iter().cloned());
    let stdin = || std::io::read_to_string(std::io::stdin()).unwrap_or_default();
    let o = il::run(&args, &stdin, &il::Env::from_process(), clock);
    out(o.stdout, o.stderr, o.code)
}

/// `il_dashboard_sync.py` on the recorded instant, with the two commands
/// [`run`] put in the environment.
pub fn sync(rest: &[String], clock: &dyn Clock) -> Outcome {
    let environ: Vec<(String, String)> = std::env::vars().collect();
    let env = |k: &str| std::env::var(k).ok();
    let cwd = std::env::current_dir().ok();
    ilsync::cli::run(
        rest,
        &ilsync::cli::Deps {
            clock,
            env: &env,
            environ: &environ,
            checkout: cwd.as_deref(),
            datg: Vec::new(),
            dashboard: Vec::new(),
            lock_wait: ilsync::LOCK_WAIT,
            prefix: PREFIX,
        },
    )
}
