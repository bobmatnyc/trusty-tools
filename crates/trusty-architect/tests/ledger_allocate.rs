//! DOC-82 LDG-2.2.3 (#10235): `State::allocate` never issues a live id, reuses
//! an archived one, and a malformed `next` is an error, never a silent `01`.
//! #12622: the counter is base 34, as `datg_ops.py` `_next_id` reads and
//! writes it; a hex-era counter reads as base 34.

use trusty_architect::ids36;
use trusty_architect::ledger::{Code, LedgerError, Prefix, State};

type R = Result<(), Box<dyn std::error::Error>>;

/// A store with code `xa`, the given live task digits and `next.T`.
fn store(live: &[&str], next_t: &str) -> Result<State, LedgerError> {
    let tasks: Vec<String> = live
        .iter()
        .map(|d| {
            format!(
                r#"{{"id":"xa-T{d}","goal":"xa-G01","title":"t","status":"open","to":"","outcome":""}}"#
            )
        })
        .collect();
    State::from_json(&format!(
        r#"{{"code":"xa","v":1,"config":{{}},"goals":[],"items":[],"tasks":[{}],"next":{{"G":"01","D":"01","A":"01","T":"{next_t}"}}}}"#,
        tasks.join(",")
    ))
}

#[test]
fn allocate_takes_the_next_free_id() -> R {
    let mut st = State::new(Code::parse("xa")?);
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T01");
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T02");
    assert_eq!(st.allocate(Prefix::Goal)?.to_string(), "xa-G01");
    assert_eq!(st.next.task, "03");
    Ok(())
}

// #12622: a counter `datg.py` advanced past `0f` is `0g`; the Rust add takes it.
#[test]
fn allocate_continues_a_base34_counter_python_wrote() -> R {
    let mut st = store(&[], "0g")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T0g");
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T0h");
    assert_eq!(st.next.task, "0i");
    Ok(())
}

// #12622: `1a` is base-34 44, never hex 26, and the counter moves to `1b`.
#[test]
fn allocate_reads_and_writes_the_counter_in_base34() -> R {
    let mut st = store(&[], "1a")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T1a");
    assert_eq!(st.next.task, "1b");
    let mut st = store(&["0f"], "0f")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T0g");
    assert_eq!(st.next.task, "0h");
    Ok(())
}

#[test]
fn allocate_wraps_past_zz_to_the_lowest_free_id() -> R {
    let mut st = store(&["zy", "zz"], "zy")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T01");
    assert_eq!(st.next.task, "02");
    let mut st = store(&[], "zz")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-Tzz");
    assert_eq!(st.next.task, "01");
    Ok(())
}

// #10235: ids are ephemeral; an archived id is not in the state, so it is free
// and a counter sitting on it hands it out again.
#[test]
fn allocate_reuses_an_id_that_left_the_state() -> R {
    let mut st = store(&[], "05")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T05");
    Ok(())
}

#[test]
fn allocate_never_reissues_a_live_id() -> R {
    let mut st = store(&["05", "06"], "05")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T07");
    let mut st = store(&["01", "02", "03", "zz"], "zz")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T04");
    Ok(())
}

#[test]
fn allocate_refuses_when_every_id_is_live() -> R {
    let live: Vec<String> = (1..ids36::SPACE as i64)
        .map(ids36::enc)
        .collect::<Result<_, _>>()?;
    let live: Vec<&str> = live.iter().map(String::as_str).collect();
    let mut st = store(&live, "01")?;
    let err = st.allocate(Prefix::Task);
    assert!(matches!(err, Err(LedgerError::NoFreeId('T'))), "{err:?}");
    assert_eq!(st.next.task, "01");
    Ok(())
}

// `00` reads as `01`, as `datg_ops.py` does (`dec(pointer) or 1`).
#[test]
fn allocate_reads_a_00_counter_as_01() -> R {
    let mut st = store(&[], "00")?;
    assert_eq!(st.allocate(Prefix::Task)?.to_string(), "xa-T01");
    Ok(())
}

#[test]
fn allocate_refuses_a_malformed_next() -> R {
    for bad in ["0o", "l1", "1", "0x1", "FF", ""] {
        let mut st = store(&[], bad)?;
        let err = st.allocate(Prefix::Task);
        assert!(
            matches!(err, Err(LedgerError::Invalid(_))),
            "{bad:?}: {err:?}"
        );
        assert_eq!(st.next.task, bad, "next unchanged");
    }
    Ok(())
}
