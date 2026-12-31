//! `trusty-memory-admin`: offline maintenance and recovery, operator only
//! (mm-T0q, refs #14699).
//!
//! Why: the verbs that open palace stores directly left `trusty-memory`, whose
//! normal access is daemon-only; this binary runs them and refuses an agent
//! caller.
//! What: parses [`AdminCli`] and hands the verb to
//! `commands::admin_cli::run_admin`, which runs the agent check first and the
//! presence check second. A presence refusal exits
//! [`PRESENCE_REFUSED_EXIT`] (77); any other error exits 1, as before.
//! Test: `commands::admin_cli::tests`, `commands::admin_gate::tests`,
//! `commands::admin_presence::tests`;
//! `admin_binary_refuses_without_presence_and_writes_nothing` for the code.

#![deny(rustdoc::broken_intra_doc_links)]

use std::process::ExitCode;

use anyhow::Result;
use clap::Parser;
use trusty_memory::commands::admin_cli::{AdminCli, run_admin};
use trusty_memory::commands::admin_presence::{PRESENCE_REFUSED_EXIT, PresenceRefused};

fn main() -> ExitCode {
    let result = trusty_memory::exit_runtime::run_main(run()).and_then(|inner| inner);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // The same `Error: {:?}` text a `Result` main printed.
            eprintln!("Error: {e:?}");
            // See #14843: a presence refusal has its own exit code.
            if e.downcast_ref::<PresenceRefused>().is_some() {
                ExitCode::from(PRESENCE_REFUSED_EXIT)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

async fn run() -> Result<()> {
    let cli = AdminCli::parse();
    trusty_common::init_tracing(cli.verbose);
    run_admin(cli.command).await
}
