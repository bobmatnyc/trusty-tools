//! `tm scope` — per-palace grants between tm sessions (#14699).
//!
//! Why: a PM session lets another session reach a palace that is not its
//! own; the daemon finds the issuer from the calling process, never a flag.
//! What: [`ScopeAction`]: `grant`, `revoke`, `grants`, and the hidden
//! `worker-seatbelt` (#14843).
//! Test: `cli_parses_every_scope_verb`.

use clap::Subcommand;

/// One `tm scope` verb.
#[derive(Debug, Subcommand)]
pub(crate) enum ScopeAction {
    /// Grant a session access to a palace. Run it from a PM session.
    Grant {
        /// The grantee's session id.
        #[arg(long = "to", value_name = "SESSION_ID")]
        to: String,
        /// The palace to open.
        #[arg(long, value_name = "PALACE_ID")]
        palace: String,
        /// `read` or `read,write`.
        #[arg(
            long,
            value_delimiter = ',',
            value_name = "read[,write]",
            required = true
        )]
        verbs: Vec<String>,
        /// How long the grant lasts, e.g. `30m`, `2h` (at most 8h).
        #[arg(long, value_name = "DURATION")]
        ttl: String,
    },
    /// Revoke a grant this session issued.
    Revoke {
        /// The grant id `tm scope grant` printed.
        grant_id: String,
    },
    /// List the live grants this session issued.
    Grants {
        /// Print the daemon's JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Internal: print the seatbelt profile of a `--settings` payload's filesystem deny (#14843).
    ///
    /// Why: only Claude Code applies a `--settings` sandbox, so the memory
    /// proof's scripted stand-in worker runs under `sandbox-exec -f` with
    /// this profile, built from the payload tm launched it with. Not for
    /// operators. The worker policy denies only the store, so the probe is
    /// `ls <data dir>/palaces`: "Operation not permitted" inside the profile,
    /// a listing outside it.
    /// Test: `cli_parses_every_scope_verb`,
    /// `worker_seatbelt_prints_the_profile_of_the_payload_14843`.
    #[command(name = "worker-seatbelt", hide = true)]
    WorkerSeatbelt {
        /// The `--settings` JSON the launch passed to `claude`.
        #[arg(long, value_name = "JSON")]
        settings: String,
    },
}
