//! How a session record stores its runtime (#13775).
//!
//! Why: a `tm` from before `tcode-micro` fails the load of the whole session
//! store on a runtime value it does not know, but ignores an unknown field.
//! What: `with` functions for a flattened [`RuntimeKind`] field. `tcode-micro`
//! is stored as `"runtime":"tcode","runtime_micro":true`; every other runtime
//! is stored as before, without the second key. An older `tm` that rewrites
//! the store drops the key, and the session is then a normal `tcode` one.
//! Test: `the_stored_runtime_form_is_pinned_and_round_trips`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::RuntimeKind;

#[derive(Serialize, Deserialize)]
struct StoredRuntime {
    #[serde(default)]
    runtime: RuntimeKind,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    runtime_micro: bool,
}

pub(crate) fn serialize<S: Serializer>(kind: &RuntimeKind, out: S) -> Result<S::Ok, S::Error> {
    let (runtime, runtime_micro) = match *kind {
        RuntimeKind::TcodeMicro => (RuntimeKind::Tcode, true),
        kind => (kind, false),
    };
    StoredRuntime {
        runtime,
        runtime_micro,
    }
    .serialize(out)
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<RuntimeKind, D::Error> {
    let stored = StoredRuntime::deserialize(input)?;
    Ok(match stored.runtime {
        RuntimeKind::Tcode if stored.runtime_micro => RuntimeKind::TcodeMicro,
        kind => kind,
    })
}
