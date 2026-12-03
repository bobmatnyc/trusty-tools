//! `trusty-architect-secondary-guard`: the Rust port of `secondary-guard.sh`
//! and `secondary-guard.py` (W2f, #12286).
//!
//! Why: the drop-in for the hook commands (`secondary-guard.sh pre-tool
//! --role architect|pm`, `... prompt`) and for the skill's `reply-check`,
//! `begin` and `sweep`.
//! What: the checkout is the nearest directory at or above the working
//! directory holding `ARCHITECT.md`, and the users directory defaults under
//! it, as the script's did under its own checkout; `SECONDARY_USERS_DIR`
//! overrides it (a PM session's hook must set it). The owner's name for two
//! deny reasons is `owner_name` from the instance config (`local/architect.json`
//! or `ARCHITECT_OWNER_NAME`), else `Owner`. Stdin is read only by the
//! commands that read it. Then `trusty_architect::secondary::cli::run`.
//! Test: `secondary_guard_binary_allows_without_context`,
//! `secondary_guard_binary_denies_a_malformed_call`.

use std::io::{Read, Write};
use std::process::ExitCode;

use trusty_architect::secondary::cli::{Options, run};
use trusty_architect::writers::find_checkout;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let environ: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let checkout = std::env::current_dir()
        .ok()
        .as_deref()
        .and_then(find_checkout);
    let env = |k: &str| std::env::var(k).ok();
    // #12286: the name comes from instance config, never from this crate.
    let owner = checkout
        .as_deref()
        .and_then(|c| trusty_architect::architect_config::load(c, &env).ok())
        .map(|c| c.owner_name)
        .or_else(|| env("ARCHITECT_OWNER_NAME"))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Owner".to_owned());
    let opts = Options {
        environ,
        checkout,
        owner,
    };
    let mut stdin = || {
        let mut buf = Vec::new();
        std::io::stdin()
            .read_to_end(&mut buf)
            .map(|_| buf)
            .map_err(|e| e.to_string())
    };
    let out = run(&args, &mut stdin, &opts);
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(1))
}
