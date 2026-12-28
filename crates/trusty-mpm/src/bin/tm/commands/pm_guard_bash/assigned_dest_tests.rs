//! #13016: [`Assigned::write_readings`] keeps the copy as written; #13033:
//! [`Assigned::readings`] returns finished readings only.

use super::super::{anchor_writes, written_writes};
use super::{AnchorWrite, Assigned, MAX_READINGS, TOO_MANY_READINGS, opaque_dest};
use crate::commands::pm_guard_bash::heredoc::scan_work::{Site, take};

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

/// `name` assigned `count` values, one after another.
fn values(name: &str, count: usize) -> String {
    (0..count).map(|n| format!("{name}=v{n}; ")).collect()
}

/// #13033: the reader builds no more readings of a word than the limit and
/// one, then refuses it.
#[test]
fn a_word_builds_no_more_readings_than_the_limit_13033() {
    let command = format!("{}echo \"S=$S\"", values("S", 40));
    let word = format!("/q{}", "/$S".repeat(40));
    let assigned = Assigned::of(&command);
    take(Site::Reading);
    assert_eq!(assigned.readings(&word), Err(TOO_MANY_READINGS));
    let built = take(Site::Reading);
    assert!(built <= MAX_READINGS as u64 + 1, "{built} built");
}

/// #13033: a name keeps a bounded number of values, a word that reads a name
/// at that bound is refused, and a word that reads another name is not.
#[test]
fn a_name_keeps_a_bounded_number_of_values_13033() {
    let appends: String = (0..12).map(|n| format!("S+=/{n}; ")).collect();
    let command = format!("T=/q/t; S=/q; {appends}echo x");
    take(Site::Reading);
    let assigned = Assigned::of(&command);
    let built = take(Site::Reading);
    assert!(built <= 16 * MAX_READINGS as u64, "{built} built");
    for word in ["$S", "${S}", "/q/$S/x"] {
        assert_eq!(assigned.readings(word), Err(TOO_MANY_READINGS), "{word}");
    }
    assert_eq!(assigned.readings("$T"), Ok(vec!["/q/t".to_owned()]));
}

/// #13033: a name one value under the limit is read in full, and one over it
/// is refused, whether or not one of the values is its own reference.
#[test]
fn the_value_limit_is_exact_13033() {
    let full = Assigned::of(&values("S", MAX_READINGS));
    assert_eq!(full.readings("$S").map(|r| r.len()), Ok(MAX_READINGS));
    for tail in ["", "echo \"S=$S\""] {
        let command = format!("{}{tail}", values("S", MAX_READINGS + 40));
        assert_eq!(
            Assigned::of(&command).readings("$S"),
            Err(TOO_MANY_READINGS),
            "{tail}"
        );
        let command = format!("echo \"S=$S\"; {}", values("S", MAX_READINGS + 40));
        assert_eq!(
            Assigned::of(&command).readings("$S"),
            Err(TOO_MANY_READINGS)
        );
    }
}

/// #13033: a copy whose sources and destination take too many readings
/// together is refused before its writes are built.
#[test]
fn a_copy_builds_a_bounded_number_of_entries_13033() {
    let sources = "$A ".repeat(20);
    let command = format!("{}{}cp {sources}$D/", values("A", 60), values("D", 60));
    let writes = written_writes(&command).expect("writes");
    let into = writes
        .iter()
        .find(|w| matches!(w, AnchorWrite::Into { .. }))
        .expect("a copy");
    let assigned = Assigned::of(&command);
    take(Site::Reading);
    let read = assigned.write_readings(into).map(|writes| writes.len());
    let built = take(Site::Reading);
    assert_eq!(read, Err(TOO_MANY_READINGS));
    assert!(built <= 22 * MAX_READINGS as u64, "{built} built");
}

/// #13033: the stated verdict for a value that grows each time it is read: a
/// value that holds its own name, or a longer name that starts with it.
#[test]
fn a_value_that_grows_by_its_own_name_is_refused_13033() {
    for command in ["T=$T/a", "T=$TMPDIR/x"] {
        assert_eq!(
            Assigned::of(command).readings("$T"),
            Err(TOO_MANY_READINGS),
            "{command}"
        );
    }
    // Braces end the name, so this value is read once.
    assert_eq!(
        Assigned::of("T=${TMPDIR}/x").readings("$T"),
        Ok(vec!["${TMPDIR}/x".to_owned()])
    );
}

/// #12322: the unresolved-destination rule refuses a chain past its own depth
/// limit, asked directly: the round limit (#13033) answers first elsewhere.
#[test]
fn an_unresolved_chain_past_the_limit_is_refused_12322() {
    let four = "A=/q/a; B=$A; C=$B; D=$C; echo x > \"$D/out.txt\"";
    assert_eq!(opaque_dest(four), None);
    let five = "A=/q/a; B=$A; C=$B; D=$C; E=$D; echo x > \"$E/out.txt\"";
    let reason = opaque_dest(five).expect("refused");
    assert!(
        reason.contains("resolves through more than 4 nested variables"),
        "{reason}"
    );
}

/// #13972: finding a command's writes reads each text of a nested command a
/// fixed number of times, not once for every wrapper level around it. The
/// commands are the #9720 shape, shorter; a count of bytes does not depend on
/// the host's speed.
#[test]
fn a_nested_command_is_read_once_per_level_13972() {
    const LEVELS: usize = 12;
    for prefix in ["time eval ", "nohup eval "] {
        for write in ["", "> /q/out"] {
            let body = "<<x a.b ".repeat(500);
            let command = format!("{}{body}{write}", prefix.repeat(LEVELS));
            take(Site::TextRead);
            let writes = anchor_writes(&command);
            let read = take(Site::TextRead);
            assert!(writes.is_ok(), "{prefix:?} {write:?}: {writes:?}");
            // Three reads of the text of each level, the innermost included.
            let bound = (3 * (LEVELS + 1) * command.len()) as u64;
            assert!(
                0 < read && read <= bound,
                "{prefix:?} {write:?}: {read} bytes read, over {bound}"
            );
        }
    }
}
