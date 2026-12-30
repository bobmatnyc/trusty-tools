//! `trusty-memory-admin`: offline maintenance and recovery, operator only
//! (mm-T0q, refs #14699).
//!
//! Why: the verbs that open palace stores directly left `trusty-memory`, whose
//! normal access is daemon-only; this binary runs them and refuses an agent
//! caller.
//! What: parses [`AdminCli`] and hands the verb to
//! `commands::admin_cli::run_admin`, which runs the agent check first.
//! Test: `commands::admin_cli::tests`, `commands::admin_gate::tests`.

#![deny(rustdoc::broken_intra_doc_links)]

use anyhow::Result;
use clap::Parser;
use trusty_memory::commands::admin_cli::{AdminCli, run_admin};

fn main() -> Result<()> {
    trusty_memory::exit_runtime::run_main(run())?
}

async fn run() -> Result<()> {
    let cli = AdminCli::parse();
    trusty_common::init_tracing(cli.verbose);
    run_admin(cli.command).await
}
