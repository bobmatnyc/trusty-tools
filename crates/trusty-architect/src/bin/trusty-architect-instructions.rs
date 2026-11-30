//! `trusty-architect-instructions`: the Rust port of `instructions.py` (#12283).
//!
//! Why: the drop-in for `python3 scripts/instructions.py ...` once parity
//! holds; it writes the same store, registry and logs under the same locks.
//! What: forwards argv and stdin to `trusty_architect::instructions::run`
//! on the system clock, the working directory as the Architect checkout.
//! The owner's name is the first `owner_handles` entry of the rig table
//! (`local/rig.json`, see #12277), else "the owner". The tm project registry
//! is not read yet (its reader, `secrets_bridge.py`, is another slice), so
//! an ADR target named by registry name is refused; an absolute path works.
//! Test: `instructions_steps_match_python_goldens` (the library).

use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;

use trusty_architect::SystemClock;
use trusty_architect::architect_config::load_rig;
use trusty_architect::instructions::{Options, run};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let env = |k: &str| std::env::var(k).ok();
    let owner = match load_rig(&cwd, &env) {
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
        checkout: cwd,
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
