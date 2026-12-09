//! Artifact freshness: glob mtimes and stamp files (MB1595). The escalation
//! flow lives in tests/sched_engine.rs.

mod common;
mod sched_support;

use common::stamp_file;
use sched_support::*;
use trusty_architect::sched::config::Registry;
use trusty_architect::sched::fresh::{Freshness, check};

fn check_job(kind: &str, path: &str) -> Registry {
    let check =
        format!(r#""check":{{"artifact":{{"type":"{kind}","path":"{path}","max_age_h":1}}}}"#);
    reg(&script("job1", "1h", &check))
}

#[test]
fn glob_freshness_uses_the_newest_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let r = check_job("glob", "out/*.md");
    let l = layout(dir.path());
    assert_eq!(check(&r.jobs[0], &l, T0), Freshness::Missing);
    stamp_file(&dir.path().join("out/old.md"), T0 - 7200);
    stamp_file(&dir.path().join("out/other.txt"), T0 - 10);
    assert_eq!(
        check(&r.jobs[0], &l, T0),
        Freshness::Stale(7200),
        "the .txt file does not match the glob"
    );
    stamp_file(&dir.path().join("out/new.md"), T0 - 600);
    assert_eq!(check(&r.jobs[0], &l, T0), Freshness::Fresh(600));
    // `~` expands to the home directory (the layout's home is the temp dir).
    stamp_file(&dir.path().join("h/x.log"), T0 - 5);
    assert_eq!(
        check(&check_job("glob", "~/h/*.log").jobs[0], &l, T0),
        Freshness::Fresh(5)
    );
}

#[test]
fn stamp_freshness_reads_the_at_field() {
    let dir = tempfile::tempdir().unwrap();
    let r = check_job("stamp", "");
    let l = layout(dir.path());
    assert_eq!(check(&r.jobs[0], &l, T0), Freshness::Missing);
    let put = |at: &str| {
        std::fs::create_dir_all(l.stamp("job1").parent().unwrap()).unwrap();
        std::fs::write(l.stamp("job1"), format!(r#"{{"at":"{at}"}}"#)).unwrap();
    };
    put("2023-11-14T23:30:00Z");
    assert_eq!(check(&r.jobs[0], &l, T0), Freshness::Fresh(1800));
    put("2023-11-14T20:00:00Z");
    assert_eq!(check(&r.jobs[0], &l, T0), Freshness::Stale(14_400));
    // meta_due.py owns the other two artifact types.
    assert_eq!(
        check(&check_job("jsonl_event", "x").jobs[0], &l, T0),
        Freshness::Unsupported
    );
    // #12294: `ids_headroom` is the store verdict; no store yet is every prefix free.
    assert_eq!(
        check(&check_job("ids_headroom", "").jobs[0], &l, T0),
        Freshness::Fresh(0)
    );
}

/// `items` docs `<prefix><01..=used>` (open, never retirable) under the layout's store.
fn fill_store(root: &std::path::Path, prefix: char, used: i64) {
    let items = root.join("local/owner-queue/items");
    std::fs::create_dir_all(&items).unwrap();
    for n in 1..=used {
        let id = format!("{prefix}{}", trusty_architect::ids36::enc(n).unwrap());
        let doc = r#"{"status": "open", "created": "2023-11-01T00:00:00Z", "updated": "2023-11-01T00:00:00Z", "version": 1}"#;
        std::fs::write(items.join(format!("{id}.json")), doc).unwrap();
    }
}

// #12294: the M09 alarm fires for a low prefix and names it; freeing ids makes the check fresh.
#[test]
fn ids_headroom_check_fails_a_low_prefix_and_escalates() {
    use trusty_architect::sched::fresh::evaluate;
    use trusty_architect::sched::state::JobState;
    let dir = tempfile::tempdir().unwrap();
    let l = layout(dir.path());
    let job = &check_job("ids_headroom", "").jobs[0];
    fill_store(dir.path(), 'D', 1155 - 40);
    assert_eq!(check(job, &l, T0), Freshness::Missing, "40 free is a miss");
    let mut js = JobState {
        last_slot: T0 - 7200,
        ..JobState::default()
    };
    assert!(evaluate(job, &mut js, &l, T0).is_none(), "first miss");
    js.last_slot = T0 - 3600;
    let alert = evaluate(job, &mut js, &l, T0).expect("the second miss escalates");
    assert_eq!(
        (alert.kind.as_str(), alert.fingerprint.as_str()),
        ("meta_miss", "job1")
    );
    assert!(
        alert
            .detail
            .contains("D: 40 free now (under the hard margin 100")
            && alert.detail.contains("retire --apply"),
        "{}",
        alert.detail
    );
    std::fs::remove_dir_all(dir.path().join("local/owner-queue/items")).unwrap();
    fill_store(dir.path(), 'D', 300);
    assert_eq!(check(job, &l, T0), Freshness::Fresh(0));
}
