//! `trusty-architect-instructions`: the Rust port of `instructions.py` (#12283).
//!
//! Why: the drop-in for `python3 scripts/instructions.py ...` once parity
//! holds; it writes the same store, registry and logs under the same locks.
//! What: forwards argv and stdin to `trusty_architect::instructions::run`
//! on the system clock. The Architect checkout is the nearest directory at
//! or above the working directory holding `ARCHITECT.md`; with none found
//! the binary exits 1 and touches nothing, environment overrides or not,
//! since schemas, ADRs and transcripts still resolve from it (#12073).
//! The owner's name is the first `owner_handles` entry of the rig table
//! (`local/rig.json`, see #12277), else "the owner". The tm project registry
//! is not read yet (its reader, `secrets_bridge.py`, is another slice), so
//! an ADR target named by registry name is refused; an absolute path works.
//! Test: `instructions_binary_refuses_outside_a_checkout`,
//! `instructions_binary_defaults_into_the_checkout`.

use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use trusty_architect::SystemClock;
use trusty_architect::architect_config::load_rig;
use trusty_architect::instructions::{Options, run};
use trusty_architect::writers::checkout_from_cwd;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // #12073: the checkout is found above the working directory, never taken
    // as it; with none, refuse before any file or lock is touched.
    let checkout = match checkout_from_cwd("instructions.py", "") {
        Ok((_, root)) => root,
        Err(refused) => {
            let _ = std::io::stderr().write_all(refused.stderr.as_bytes());
            return ExitCode::from(u8::try_from(refused.code).unwrap_or(2));
        }
    };
    let env = |k: &str| std::env::var(k).ok();
    let owner = match load_rig(&checkout, &env) {
        Ok(rig) => rig
            .owner_handles
            .first()
            .cloned()
            .unwrap_or_else(|| "the owner".into()),
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "instructions: {e}");
            return ExitCode::from(2);
        }
    };
    let opts = Options {
        checkout,
        env: &env,
        clock: Arc::new(SystemClock),
        owner,
        projects: Vec::new(),
    };
    let out = run(&args, &mut std::io::stdin(), &opts);
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
