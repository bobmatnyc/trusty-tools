//! `trusty-architect-usage-probe <session> <pane> <account>`: the Rust port
//! of `usage-probe.sh` (#12030 P3c4).
//!
//! Why: the drop-in for the script, whose ingest runs the unlocked Python
//! writer; this one records through the locked Rust ledger writer.
//! What: checks the three arguments, finds the Architect checkout at or
//! above the working directory (exit 1 and no tmux call without one), reads
//! the usage paths as `usage.py` does, and runs
//! `trusty_architect::poller::steps::usage::probe::run` against `tmux` on
//! `PATH` and the system clock.
//! Test: `test_usage_probe_types_reads_escapes_and_ingests`,
//! `a_hung_tmux_under_the_probe_is_killed_with_its_group_and_reaped`.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use trusty_architect::SystemClock;
use trusty_architect::poller::steps::usage::UsagePaths;
use trusty_architect::poller::steps::usage::probe::{Probe, ProbeArgs, probe_tmux, run};
use trusty_architect::writers::{Outcome, checkout_from_cwd};

const PROG: &str = "trusty-architect-usage-probe";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match ProbeArgs::parse(PROG, &argv) {
        Ok(a) => a,
        Err(refused) => return finish(&refused),
    };
    let root = match checkout_from_cwd(PROG, "") {
        Ok((_, root)) => root,
        Err(refused) => return finish(&refused),
    };
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let get = |k: &str| std::env::var(k).ok();
    let paths = match UsagePaths::from_env(&root, &home, &get) {
        Ok(p) => p,
        Err(e) => {
            return finish(&Outcome {
                stdout: String::new(),
                stderr: format!("{PROG}: {e}\n"),
                code: 1,
            });
        }
    };
    let tmux = probe_tmux(&get, "tmux");
    let probe = Probe {
        tmux: &tmux,
        clock: &SystemClock,
        env: &get,
        paths: &paths,
    };
    finish(&run(&args, &probe))
}

fn finish(out: &Outcome) -> ExitCode {
    // A closed pipe on the reader's side is not this program's failure.
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(2))
}
