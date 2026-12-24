//! A write whose destination a variable the same command assigns spells as a
//! secret-bearing name.
//!
//! Why: the #7266 rule judges the words of a command, so a destination built
//! from an assigned variable plus a literal suffix named no secret file while
//! the `Write` tool to the same path is refused.
//! What: [`assigned_dest_secret_write`] reads every write destination through
//! the command's assignments (`pm_guard_bash::assigned_write_readings`) and
//! refuses the first reading the `Write` tool's own predicate refuses
//! (`denies_as_a_read_target`). The words as written are not re-judged here,
//! so a command with no assigned variable in a destination is judged exactly
//! as before.
//! Test: `a_variable_destination_resolving_to_a_secret_name_is_refused_t8m`,
//! `an_ordinary_variable_destination_stays_allowed_t8m`.

use crate::commands::pm_guard_bash::assigned_write_readings;
use crate::commands::pm_guard_secret_read::{Scan, denies_as_a_read_target, deny_reason};
use crate::commands::pm_guard_work_budget::spend;

/// The deny for a write destination an assigned variable resolves to a
/// secret-bearing name; `None` when every reading is ordinary.
///
/// What: a destination with more readings than the guard resolves is refused,
/// and so is a command that assigns a variable and writes where the guard
/// cannot place the write.
/// Test: `a_variable_destination_resolving_to_a_secret_name_is_refused_t8m`,
/// `an_unplaceable_write_through_an_assigned_variable_is_refused_t8m`.
pub(crate) fn assigned_dest_secret_write(command: &str) -> Option<String> {
    let readings = match assigned_write_readings(command) {
        Ok(readings) => readings,
        Err(what) => {
            return Some(format!(
                "`tm hook --pm-guard` refused this command (#7266): it assigns a variable and \
                 writes where the guard cannot follow ({what}), so the guard cannot rule out \
                 a secret-bearing destination."
            ));
        }
    };
    let hit = readings.iter().find(|reading| {
        // Each reading is compared with every secret-name pattern.
        spend(2_048 + 8 * reading.len());
        denies_as_a_read_target(reading, Scan::Argv)
    })?;
    Some(deny_reason(
        hit,
        "a write destination a variable assigned in the same command spells",
    ))
}
