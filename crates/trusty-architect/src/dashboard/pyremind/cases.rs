//! The `remind` arm of the shared `dashboard_add` replay driver (#12029 P2i).
//!
//! Why: the recordings exercise `POST /api/remind` through the same driver
//! as the add form, so one scripted ledger serves both.
//! What: [`answer`]: the case's body through [`super::post`] on the
//! scripted ledger, as the driver's reply line.
//! Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-remind`).

use crate::dashboard::pyadd::cases::reply_line;
use crate::dashboard::pyadd::ledger::Ledger;
use crate::pyjson_load::PyValue;
use crate::pyval::get;

/// One `{"op": "remind", "il", "body"}` case's reply line.
pub(crate) fn answer(l: &dyn Ledger, case: &PyValue, now: f64) -> String {
    let il = match get(case, "il") {
        Some(PyValue::Str(v)) => v.as_str(),
        _ => "",
    };
    let null = PyValue::Null;
    reply_line(&super::post(l, il, get(case, "body").unwrap_or(&null), now))
}
