//! `trusty-architect-cli-profile`: the Rust port of `cli-profile.py` (#12285).
//!
//! Why: the drop-in for the script's command line; every project CLI call
//! runs through `run` so the mapped account is used.
//! What: forwards argv to `trusty_architect::profiles::cli::run` with the
//! process environment, the system runner, and `exec` for `run`. The
//! Architect checkout is the nearest directory at or above the working
//! directory holding `ARCHITECT.md` (the default table is under it).
//! Test: `profiles_cli_matches_python_goldens` (tests/profiles_parity.rs).

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};

use trusty_architect::profiles::SystemRunner;
use trusty_architect::profiles::cli::{Options, run};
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

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let checkout = std::env::current_dir()
        .ok()
        .as_deref()
        .and_then(find_checkout);
    let environ = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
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
