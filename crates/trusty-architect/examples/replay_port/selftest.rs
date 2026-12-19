//! The `replay_port` mirror of the runtime_selftest driver (#12087).
//!
//! Why: the recordings run the frozen script through
//! `tests/fixtures/replay/runtime_selftest/driver.py`, which builds what a
//! text recording cannot hold: file ages, exec bits, a SQLite file and a
//! dashboard port.
//! What: [`run`] reads the same `case.json`, builds the same things in the
//! working directory, and runs the port on the frozen clock with this
//! example as every ported child ([`datg`], `dashboard-db`, [`sync`]), so
//! the children stamp the stores at the recorded instant too. It names the
//! sandbox root as the canary root.
//! Test: `runtime_selftest_recordings_replay_clean_against_the_port`.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use trusty_architect::runtime_selftest::{Commands, Limits, Options, run as selftest};
use trusty_architect::writers::Outcome;
use trusty_architect::{Clock, FakeClock, il, ilsync};

use super::drivers::out;
use super::tasks_w3d::build_db;

/// The made-up ledger code of the recordings (`PREFIX` in `shim.py`).
const PREFIX: &str = "zq-";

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

/// The driver's `serve`: each request path gets its raw reply; with no
/// replies, the address of a port just closed.
fn serve(replies: Option<BTreeMap<String, String>>) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let addr = listener.local_addr()?;
    if let Some(replies) = replies {
        std::thread::spawn(move || {
            for mut conn in listener.incoming().flatten() {
                let (mut head, mut buf) = (Vec::new(), [0_u8; 4096]);
                while !head.ends_with(b"\r\n\r\n") {
                    match conn.read(&mut buf) {
                        Ok(n) if n > 0 => head.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let head = String::from_utf8_lossy(&head);
                let path = head.split_whitespace().nth(1).unwrap_or_default();
                if let Some(reply) = replies.get(path) {
                    let _ = conn.write_all(reply.as_bytes());
                }
            }
        });
    }
    Ok(addr)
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
    let mut args = vec![
        "--canary-root".to_owned(),
        root.to_string_lossy().into_owned(),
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
