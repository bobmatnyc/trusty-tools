//! #12622 criterion C: `show` warns once `state.json` is past the 8 KB bar
//! (LDG-2.8.5) and says nothing at or under it. The warning is its own value,
//! so the stdout `show` prints stays the prototype's bytes (the parity corpus
//! pins `show` on stores over 8 KB).

use std::fs;

use trusty_architect::ledger::init_store;
use trusty_architect::ledger::rpc::StoreRef;
use trusty_architect::ledger::writer;

type R = Result<(), Box<dyn std::error::Error>>;

#[test]
fn ledger_show_warns_past_the_size_bars_only() -> R {
    let tmp = tempfile::tempdir()?;
    let root = fs::canonicalize(tmp.path())?;
    let paths = init_store(
        &root.join("codes.json"),
        &root,
        "pm-a",
        "th",
        "2026-10-21T09:00Z",
        &|_| true,
    )?;
    let store = StoreRef {
        project: root.clone(),
        session: "pm-a".into(),
    };
    let body = fs::read_to_string(&paths.state)?.trim_end().to_owned();
    assert!(body.is_ascii() && body.len() < 8000, "{body}");
    let (brief, full) = (writer::show(&store, true)?, writer::show(&store, false)?);
    let over = |n: usize| format!("SIZE: state.json {n} B over the 8192 B bar; run prune");
    let refused = |n: usize| format!("{}; a write that grows it is refused (> 16384 B)", over(n));
    for (size, want) in [
        (8191_usize, None),
        (8192, None),
        (8193, Some(over(8193))),
        (16384, Some(over(16384))),
        (16385, Some(refused(16385))),
    ] {
        // Trailing spaces pad the store to `size` bytes; JSON ignores them.
        fs::write(&paths.state, format!("{body:<size$}"))?;
        assert_eq!(fs::metadata(&paths.state)?.len(), size as u64);
        assert_eq!(writer::show_warning(&store)?, want, "{size} B");
        assert_eq!(writer::show(&store, true)?, brief, "{size} B: brief stdout");
        assert_eq!(writer::show(&store, false)?, full, "{size} B: full stdout");
    }
    Ok(())
}
