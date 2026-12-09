//! `trusty-architect-rc restore <session>... | disconnect <session> | url
//! <session>`: the Rust port of `rc-restore.sh`, `rc-disconnect.sh` and
//! `rc_urls.py` (#12281).
//!
//! Why: the drop-in for the three scripts, one binary with a verb each.
//! What: finds the Architect checkout at or above the working directory (for
//! the default `inbox/relaunch.log`; `RC_RESTORE_LOG` / `RC_URL_LOG` make it
//! optional) and runs `trusty_architect::rc::cli::run_live` on the system
//! clock.
//! Test: `the_binary_prints_a_logged_url_and_refuses_bad_usage`.

use std::io::Write;
use std::process::ExitCode;

use trusty_architect::SystemClock;
use trusty_architect::rc::cli::run_live;
use trusty_architect::writers::find_checkout;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let checkout = std::env::current_dir().ok().and_then(|d| find_checkout(&d));
    let env = |k: &str| std::env::var(k).ok();
    let out = run_live(&argv, &SystemClock, &env, checkout.as_deref());
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
