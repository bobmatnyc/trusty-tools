//! `tm turns` runner (#12897).
//!
//! Why: the clap surface lives in `cli/actions/turns.rs`; this binds it to the
//! core reader and prints text or JSON.
//! What: [`run`] reads the turns ledger under the root the hook writes to —
//! `managed_root::resolve_managed_paths`, which honours `TRUSTY_MPM_ROOT` —
//! never `FrameworkPaths::default()`, which does not.
//! Test: `cli_parses_turns`; the reader in `core/turn_ledger_tests.rs`; the
//! shared root end to end in `tests/tm_turn_ledger_12897.rs`.

use anyhow::Context;
use trusty_mpm::core::turn_ledger_read::{list_turns, render_turns};

use crate::cli::TurnsArgs;

/// Run `tm turns`.
pub(crate) fn run(args: &TurnsArgs) -> anyhow::Result<()> {
    let root = super::managed_root::resolve_managed_paths(None)?.root;
    let listing = list_turns(&root, args.session.as_deref(), args.limit);
    if args.json {
        let text = serde_json::to_string_pretty(&listing).context("serialise turn listing")?;
        println!("{text}");
    } else {
        print!("{}", render_turns(&listing));
    }
    Ok(())
}
