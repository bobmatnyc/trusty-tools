//! How a session record stores its stop cause (#13833).
//!
//! Why: a `tm` from before [`StopCause::Completed`] fails the load of the
//! whole session store on a cause it does not know, and a rolled-back daemon
//! then starts on an empty store. It ignores an unknown field.
//! What: `with` functions for a flattened `Option<StopCause>` field.
//! `Completed` is stored as `"stop_cause":"deliberate","stop_completed":true`,
//! so an older `tm` reads a finished run as deliberately stopped and leaves it
//! down. Every other cause is stored as before, without the second key. Only
//! that pair reads back as `Completed`. An older `tm` that rewrites the store
//! drops the key, and the run is then a deliberate stop.
//! Test: `a_completed_record_round_trips_and_loads_in_an_older_tm` in
//! `record_tests.rs`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::record::StopCause;

#[derive(Serialize, Deserialize)]
struct StoredStopCause {
    #[serde(default)]
    stop_cause: Option<StopCause>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    stop_completed: bool,
}

pub(crate) fn serialize<S: Serializer>(
    cause: &Option<StopCause>,
    out: S,
) -> Result<S::Ok, S::Error> {
    let (stop_cause, stop_completed) = match *cause {
        Some(StopCause::Completed) => (Some(StopCause::Deliberate), true),
        cause => (cause, false),
    };
    StoredStopCause {
        stop_cause,
        stop_completed,
    }
    .serialize(out)
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<StopCause>, D::Error> {
    let stored = StoredStopCause::deserialize(input)?;
    Ok(match stored.stop_cause {
        Some(StopCause::Deliberate) if stored.stop_completed => Some(StopCause::Completed),
        cause => cause,
    })
}
