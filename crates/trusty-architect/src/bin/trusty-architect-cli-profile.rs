//! `trusty-architect-cli-profile`: the Rust port of `cli-profile.py` (#12285).
//!
//! Why: the drop-in for the script's command line; every project CLI call
//! runs through `run` so the mapped account is used.
//! What: forwards argv to `trusty_architect::profiles::cli::run` with the
//! process environment, the system runner, and `exec` for `run`. The
//! Architect checkout is the nearest directory at or above the working
//! directory holding `ARCHITECT.md` (the default table is under it).
//! #12295 W3f-1: two more verbs run the secrets client instead of the
//! profile table: `db-ro ARGS` (`db-ro.py`) and `secret-run ARGS`
//! (`secret-run.py`); their exit code is the low byte of the script's, as
//! `sys.exit(n)` gives.
//! Test: `profiles_cli_matches_python_goldens` (tests/profiles_parity.rs),
//! `the_binary_runs_db_ro` (tests/dbro_parity.rs).

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};

use trusty_architect::profiles::SystemRunner;
use trusty_architect::profiles::cli::{Options, run};
use trusty_architect::secrets_client;
use trusty_architect::writers::find_checkout;

fn exec(file: &str, argv: &[String], env: &[(String, String)]) -> Option<std::io::Error> {
    let mut cmd = Command::new(file);
    cmd.args(argv.get(1..).unwrap_or(&[]))
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)));
    if let Some(a0) = argv.first() {
        cmd.arg0(a0);
    }
    Some(cmd.exec())
}

/// #12295: `db-ro` and `secret-run` route to the secrets client.
fn secrets_verb(
    args: &[String],
    checkout: Option<std::path::PathBuf>,
    environ: &[(String, String)],
) -> Option<trusty_architect::spec_drift::Outcome> {
    let (first, rest) = args.split_first()?;
    let opts = secrets_client::Options {
        environ: environ.to_vec(),
        cwd: std::env::current_dir().unwrap_or_default(),
        checkout,
        proc: &secrets_client::SystemProc,
    };
    match first.as_str() {
        "db-ro" => Some(secrets_client::dbro::run(rest, &opts)),
        "secret-run" => Some(secrets_client::secret_run::run(rest, &opts)),
        _ => None,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let checkout = std::env::current_dir()
        .ok()
        .as_deref()
        .and_then(find_checkout);
    let environ: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    if let Some(out) = secrets_verb(&args, checkout.clone(), &environ) {
        let _ = std::io::stdout().write_all(out.stdout.as_bytes());
        let _ = std::io::stderr().write_all(out.stderr.as_bytes());
        // `sys.exit(n)` exits with the low byte of n.
        return ExitCode::from(u8::try_from(out.code & 0xFF).unwrap_or(2));
    }
    let opts = Options {
        checkout,
        environ,
        runner: &SystemRunner,
        exec: &exec,
    };
    let out = run(&args, &opts);
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
