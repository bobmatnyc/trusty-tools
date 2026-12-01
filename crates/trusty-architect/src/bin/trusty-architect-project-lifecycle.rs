//! `trusty-architect-project-lifecycle`: the Rust port of `project_lifecycle.py` (#12287).
//!
//! Why: the drop-in for the script's command line once the parity gate passes.
//! What: forwards argv to `trusty_architect::lifecycle::cli::run`. The
//! context is the script's: archives under `~/trusty-mpm-projects/archives`,
//! memory copies under `~/.trusty-memory/archives`, and the state and ledger
//! in the Architect checkout's `local/` (the nearest directory at or above
//! the working directory holding `ARCHITECT.md`). The owner-to-gh-dir table
//! comes from the checkout's rig file (`local/rig.json`). No checkout, or an
//! unreadable rig file: exit 1 before any outside call. A dry run is the
//! default; `--live` changes things.
//! Test: `shipped_project_lifecycle_without_a_checkout_exits_1`,
//! `lifecycle_cli_matches_the_goldens`.

use std::io::Write;
use std::process::ExitCode;

use trusty_architect::architect_config::load_rig;
use trusty_architect::lifecycle::cli::run;
use trusty_architect::lifecycle::{Ctx, SystemPorts};
use trusty_architect::writers::find_checkout;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let environ: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let make_ctx = || -> Result<Ctx, String> {
        let checkout = std::env::current_dir()
            .ok()
            .as_deref()
            .and_then(find_checkout)
            .ok_or("no Architect checkout (ARCHITECT.md) at or above the working directory")?;
        let env = |k: &str| environ.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let rig = load_rig(&checkout, &env).map_err(|e| e.to_string())?;
        let home = env("HOME").unwrap_or_default();
        let local = checkout.join("local");
        let ports = SystemPorts::new(environ.clone(), rig.gh_config_dirs);
        Ok(Ctx::new(
            Box::new(ports),
            &format!("{home}/trusty-mpm-projects/archives"), // path-literal: allow (#11821; #12287 Python parity)
            &format!("{home}/.trusty-memory/archives"),
            &local.join("project-lifecycle.json").to_string_lossy(),
            &local.join("project-lifecycle.jsonl").to_string_lossy(),
        ))
    };
    let out = run(&args, make_ctx);
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
