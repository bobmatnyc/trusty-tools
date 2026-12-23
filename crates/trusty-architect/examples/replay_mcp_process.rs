//! Replay entry for the shipped `trusty-architect-mcp` wiring (#13503).
//!
//! Why: the recordings ran on a frozen clock and a counter nonce, and the
//! shipped binary reads only the system clock and `/dev/urandom` (#12028,
//! D6a), so a replay of the binary itself differs wherever a timestamp, a
//! message age, a nonce or a message id reaches output. This example never
//! ships.
//! What: runs `trusty_architect::mcp::cli::run_process`, the binary's whole
//! process wiring (checkout, status commands, verifier), on the instant in
//! [`CLOCK_ENV`] (else the system clock) and the recorder's nonce,
//! `00000001`, `00000002`, ... (the `architect_mcp` driver's).
//! Test: `architect_mcp_recordings_replay_clean_against_the_shipped_wiring`.

use std::process::ExitCode;

use trusty_architect::mcp::cli;
use trusty_architect::replay::CLOCK_ENV;
use trusty_architect::{Clock, FakeClock, SystemClock};

fn main() -> ExitCode {
    let frozen = std::env::var(CLOCK_ENV)
        .ok()
        .and_then(|v| v.parse::<i64>().ok());
    let clock: Box<dyn Clock> = match frozen {
        Some(t) => Box::new(FakeClock::new(t as f64)),
        None => Box::new(SystemClock),
    };
    // #13503: the recorder's counter nonce, as `replay_port architect_mcp` uses.
    let n = std::cell::Cell::new(0u32);
    let nonce = || -> std::io::Result<String> {
        n.set(n.get() + 1);
        Ok(format!("{:08x}", n.get()))
    };
    let code = cli::run_process(clock.as_ref(), &nonce);
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
