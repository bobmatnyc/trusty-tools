//! `trusty-architect-secondary-guard`: the Rust port of `secondary-guard.sh`
//! and `secondary-guard.py` (W2f, #12286).
//!
//! Why: the drop-in for the hook commands (`secondary-guard.sh pre-tool
//! --role architect|pm`, `... prompt`) and for the skill's `reply-check`,
//! `begin` and `sweep`; `cancel` is this program's own (#13886).
//! What: the checkout is the nearest directory at or above the working
//! directory holding `ARCHITECT.md`, and the users directory defaults under
//! it, as the script's did under its own checkout; `SECONDARY_USERS_DIR`
//! overrides it (a PM session's hook must set it). The owner's name for two
//! deny reasons is `owner_name` from the instance config (`local/architect.json`
//! or `ARCHITECT_OWNER_NAME`), else `Owner`. Stdin is read only by the
//! commands that read it. Then `trusty_architect::secondary::cli::run`, and
//! `trusty_architect::secondary::emit::emit` for its output.
//! `run-tool` and `run-start` (#13886) go to
//! `trusty_architect::secondary::run::main` before any of that.
//! Test: `secondary_guard_binary_allows_without_context`,
//! `secondary_guard_binary_denies_a_malformed_call`,
//! `a_line_that_cannot_be_printed_stages_nothing`.

use std::io::Read;
use std::process::ExitCode;

use trusty_architect::secondary::cli::{Options, run};
use trusty_architect::secondary::emit::emit;
use trusty_architect::writers::find_checkout;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // #13886: a separate run's hooks come first: they never read the checkout,
    // the environment or the old guard's state.
    if let Some(code) = trusty_architect::secondary::run::main(&args) {
        return ExitCode::from(code);
    }
    let checkout = std::env::current_dir()
        .ok()
        .as_deref()
        .and_then(find_checkout);
    // #12599: one owner lookup, shared with the routed hooks.
    let opts = Options::from_process(checkout);
    let mut stdin = || {
        let mut buf = Vec::new();
        std::io::stdin()
            .read_to_end(&mut buf)
            .map(|_| buf)
            .map_err(|e| e.to_string())
    };
    let out = run(&args, &mut stdin, &opts);
    // #13879: a lost `begin` line is a failure; any other closed pipe is not.
    let code = emit(&out, &opts, &mut std::io::stdout(), &mut std::io::stderr());
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
