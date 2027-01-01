//! `tm turns` flags — read the per-turn ledger (#12897).
//!
//! Why: turn records must be readable by a `tm` command (issue #12897
//! criterion 1).
//! What: [`TurnsArgs`] — `--session`, `--json`, `--limit`.
//! Test: `cli_parses_turns`.

/// Flags for `tm turns`.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct TurnsArgs {
    /// Show only this Claude Code session's rows.
    #[arg(long, value_name = "ID")]
    pub(crate) session: Option<String>,
    /// Print the listing as JSON.
    #[arg(long)]
    pub(crate) json: bool,
    /// Show at most this many turns, newest kept, each with all its rows; 0 shows all.
    // #14808: a turn is several request rows; the limit counts turns.
    #[arg(long, default_value_t = 50)]
    pub(crate) limit: usize,
}
