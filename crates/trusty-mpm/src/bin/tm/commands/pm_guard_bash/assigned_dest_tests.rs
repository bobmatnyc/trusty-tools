//! #13016: [`Assigned::write_readings`] keeps the copy as written.

use super::super::written_writes;
use super::{AnchorWrite, Assigned};

/// #13016 (e): a source reading whose basename equals a name already given
/// still counts as a reading, so the copy as written is still emitted.
#[test]
fn renamed_survives_a_basename_equal_to_an_existing_name_13016() {
    let command = "P=/q/config.toml; D=$(mktemp -d); cp config.toml $P $D/x";
    let writes = written_writes(command).expect("writes");
    let into = writes
        .iter()
        .find(|w| matches!(w, AnchorWrite::Into { .. }))
        .expect("a copy");
    let readings = Assigned::of(command)
        .write_readings(into)
        .expect("readings");
    assert!(
        readings
            .iter()
            .any(|w| matches!(w, AnchorWrite::Into { dest, .. } if dest == "$D/x")),
        "{readings:?}"
    );
}
