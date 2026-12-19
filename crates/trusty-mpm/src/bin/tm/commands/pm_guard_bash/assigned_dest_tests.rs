//! #13016: [`Assigned::write_readings`] keeps the copy as written; #13033:
//! [`Assigned::readings`] returns finished readings only.

use super::super::written_writes;
use super::{AnchorWrite, Assigned, TOO_MANY_READINGS};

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

/// #13033: words that need more rounds than the limit, as `(command, word)`.
fn words_over_the_limit() -> [(&'static str, &'static str); 2] {
    [
        ("echo x", "/q/${A:-a}/${B:-b}/${C:-c}/${D:-d}/${E:-e}"),
        ("A=a; B=b; C=c; D=d; E=e", "/q/$A/$B/$C/$D/$E"),
    ]
}

/// #13033: a word that needs more rounds than the limit is refused.
#[test]
fn a_reading_past_the_round_limit_is_refused_13033() {
    let read: Vec<_> = words_over_the_limit()
        .iter()
        .map(|(command, word)| Assigned::of(command).readings(word))
        .filter(|read| *read != Err(TOO_MANY_READINGS))
        .collect();
    assert!(read.is_empty(), "{read:#?}");
}

/// #13033: a word that finishes in the last round is read in full, and an
/// expansion the reader leaves as written stays in it.
#[test]
fn a_reading_at_the_round_limit_is_finished_13033() {
    for (command, word) in words_over_the_limit() {
        let cut = word.rfind("/$").expect("a last part");
        for tail in ["", "/$n", "/${n:+x}.$$"] {
            let word = format!("{}{tail}", &word[..cut]);
            assert_eq!(
                Assigned::of(command).readings(&word),
                Ok(vec![format!("/q/a/b/c/d{tail}")]),
                "{command}: {word}"
            );
        }
    }
}

/// #13033: a name whose value is its own reference stays as written, and
/// every other reference in the word is read.
#[test]
fn a_self_reference_stays_as_written_13033() {
    let assigned = Assigned::of("T=/q/a; E=config.toml; echo \"T=$T\"");
    assert_eq!(assigned.readings("$T"), Ok(vec!["/q/a".to_owned()]));
    let assigned = Assigned::of("E=config.toml; echo \"T=$T\"");
    assert_eq!(
        assigned.readings("/q/$T/$E"),
        Ok(vec!["/q/$T/config.toml".to_owned()])
    );
}
