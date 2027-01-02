//! Organizes directory trees: a plan first, a separate apply, and undo.
//!
//! Why: #14734. Assistants sort a user's files, and the user must see what
//! will happen and be able to take it back.
//! What: [`plan()`] reads the tree and writes nothing. [`apply()`] checks the
//! whole plan, moves files without ever replacing one, and leaves a
//! [`Receipt`]. [`undo()`] moves them back. All three work only inside the
//! [`Scope`] the caller grants. Files are moved, never copied, linked or
//! deleted. Supports macOS and Linux.
//! Test: `src/tests/`, and the example below.
//!
//! ```
//! use trusty_filer::{Job, Match, Organize, Receipt, Rule, Scope, apply, plan, undo};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let project = tempfile::tempdir()?;
//! let receipts = tempfile::tempdir()?;
//! let bill = project.path().join("bill.pdf");
//! std::fs::write(&bill, "42")?;
//!
//! let scope = Scope::new([project.path()])?;
//! let job = Job::Organize(Organize {
//!     sources: vec![project.path().into()],
//!     target: project.path().into(),
//!     rules: vec![Rule {
//!         when: Match { extensions: vec!["pdf".into()], ..Match::default() },
//!         into: "Finance".into(),
//!     }],
//! });
//!
//! // Nothing changes until the plan is applied.
//! let planned = plan(&scope, &job)?;
//! assert_eq!(planned.ops.len(), 2); // the folder, then the file
//! assert!(bill.exists());
//!
//! let file = receipts.path().join("run-1.jsonl");
//! let receipt = apply(&scope, &planned, &file)?;
//! assert!(receipt.is_complete());
//! assert!(project.path().join("Finance/bill.pdf").exists());
//! assert!(plan(&scope, &job)?.is_empty());
//!
//! let report = undo(&scope, &Receipt::load(&scope, &file)?)?;
//! assert!(report.is_complete());
//! assert!(bill.exists());
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod apply;
mod error;
mod facts;
mod host;
mod model;
mod names;
mod plan;
mod receipt;
mod rules;
mod scope;
mod times;
mod undo;
mod view;
mod walk;

#[cfg(test)]
mod tests;

pub use apply::apply;
pub use error::FilerError;
pub use model::{
    Confidence, Job, Method, Op, Organize, PLAN_FORMAT, Plan, Skip, SkipReason, Stamp, StampKind,
    Warning,
};
pub use plan::plan;
pub use receipt::{Failure, RECEIPT_FORMAT, Receipt, Step, StepState};
pub use rules::{Match, Rule};
pub use scope::Scope;
pub use times::{FolderTime, KeptTime, Mtime};
pub use undo::{Kept, UndoReport, undo};
