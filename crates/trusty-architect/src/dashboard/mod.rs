//! The Architect dashboard store: #10063 PR 1, the store core.
//!
//! Why: the dashboard's documents live in a Python prototype store
//! (`dashboard_store.py` and friends). DOC-82 wants one implementation, in
//! this crate, that the tm daemon hosts (LDG-1.1, owner ruling Dbc), and it
//! must leave the prototype's bytes until the prototype is removed (LDG-1.5).
//! What: [`store`] (the [`Store`] in the `dir` and `jsonl` formats, locking,
//! versions, all-or-nothing batches), [`canonical`] (the two byte
//! encodings), [`ids`] (path-safe names and the recycled id space),
//! [`derive`](mod@derive) and [`tally`](mod@tally) (the one count path and the footer), and
//! [`schema_check`] (the schema hook and the keyword-subset validator).
//! PR 2 adds the change log, the prune log ([`PruneLog`]), [`Store::fsck`],
//! [`Store::validate`], the secret refusal and the letter-case refusal.
//! PR 3 adds [`rpc`] (the `mpm.architect.dashboard.*` request types and
//! exit classes) and [`verbs`] (one body per verb and the CLI's stdout),
//! which the daemon, the MCP tool and `tm architect dashboard` share.
//! #12029 P2d adds [`pyids`] and [`pyqual`], the `dashboard_ids.py` and
//! `dashboard_qual.py` ports on the [`store::py`] store. #12029 P2e adds
//! [`pyanswers`] (`owner_answers.py`, `pending-answers.py`) and runs the live
//! tally and the poller's owner events on [`pyderive`]'s rules. #12029 P2g
//! adds [`pydb`] (`dashboard-db.py`'s command line on that store). #12029
//! P2h adds [`pyupdates`] (`dashboard_updates.py`) and [`pyattach`]
//! (`dashboard_attach.py`). #12029 P2i adds [`pyadd`] (`dashboard_add.py`)
//! and [`pyremind`] (`dashboard_remind.py`).
//! Test: `tests/dashboard_golden.rs`, `tests/dashboard_store.rs`,
//! `tests/dashboard_tally.rs`, `tests/dashboard_case.rs`, `tests/dashboard_log.rs`,
//! `tests/dashboard_hardening.rs`, `tests/dashboard_verbs.rs`.
//!
//! # Spec References
//! - [`SPEC-LEDGER-02~draft`](docs/specs/DOC-82-portfolio-intent-ledger-dashboard.md#SPEC-LEDGER-02~draft)
//! - [`SPEC-LEDGER-05~draft`](docs/specs/DOC-82-portfolio-intent-ledger-dashboard.md#SPEC-LEDGER-05~draft)

pub mod canonical;
pub mod derive;
mod error;
pub mod ids;
// #10063 PR 3: the method types and the verb bodies.
pub mod harness; // See #12302 W5b
pub mod pending;
pub mod pyadd; // See #12029 P2i
pub mod pyanswers; // See #12029 P2e
pub mod pyattach; // See #12029 P2h
pub mod pydb; // See #12029 P2g
pub mod pyderive; // See #12029 P2b
pub mod pyids; // See #12029 P2d
pub mod pyjsonl; // See #12029 P2b
pub mod pyqual; // See #12029 P2d
pub mod pyremind; // See #12029 P2i
pub mod pyupdates; // See #12029 P2h
pub mod rpc;
pub mod schema_check;
pub mod serve; // See #12302 W5b
pub mod store;
pub mod tally;
pub mod verbs;
pub mod views; // See #12299

pub use derive::{GoalSessions, RunProgress, goal_sessions, ordered, run_progress};
pub use error::DashError;
pub use schema_check::{SchemaDir, SchemaMode, SchemaSet};
pub use store::{
    DeleteArchive, Doc, Format, ListQuery, Op, OpResult, PruneLog, Removed, Snapshot, Store,
    Validation,
};
pub use tally::{Footer, FooterLinks, Tally, footer, questions_part, tally, tally_line};
