//! `ta plan run`'s loop and wait (#12836).
//! Test: this file IS the test.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use chrono_tz::Tz;

use super::tick_tests::FakePoster;
use super::utc;
use crate::plan::rule::{Rule, parse_every};
use crate::plan::run::{RESCAN, run_loop, wait_for};
use crate::plan::store::{NewPlan, PlanStore};

#[test]
fn the_rescan_bound_is_under_a_minute() {
    assert!(RESCAN <= Duration::from_secs(60), "{RESCAN:?}");
}

#[test]
fn the_wait_is_bounded_by_the_rescan() {
    let now = utc("2027-01-01T00:00:00Z");
    let rescan = Duration::from_secs(30);
    assert_eq!(wait_for(None, now, rescan), rescan);
    assert_eq!(
        wait_for(Some(utc("2027-01-01T00:00:05Z")), now, rescan),
        Duration::from_secs(5)
    );
    assert_eq!(
        wait_for(Some(utc("2027-01-02T00:00:00Z")), now, rescan),
        rescan
    );
    assert_eq!(
        wait_for(Some(utc("2026-12-31T00:00:00Z")), now, rescan),
        Duration::from_secs(1),
        "an overdue run waits the minimum, never zero"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_picks_up_a_plan_added_by_another_writer() {
    let root = tempfile::tempdir().expect("root");
    let home = root.path().join("demo-a");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::write(home.join("instructions.md"), "You help.\n").expect("md");
    let poster = Arc::new(FakePoster::default());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let runner = {
        let root = root.path().to_path_buf();
        let poster = Arc::clone(&poster);
        tokio::spawn(async move {
            let shutdown = async move {
                let _ = stopped.await;
            };
            run_loop(
                &root,
                poster.as_ref(),
                Duration::from_millis(100),
                shutdown,
                |_| {},
            )
            .await;
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(poster.keys().is_empty());

    // Another writer adds a plan whose first slot is already due.
    let writer = PlanStore::at(home.join("stores").join("plans.jsonl"));
    let anchor = Utc::now() - chrono::Duration::minutes(2);
    writer
        .add(
            NewPlan {
                assistant: "demo-a".to_string(),
                title: "t".to_string(),
                instruction: "i".to_string(),
                rule: Rule::Every {
                    secs: parse_every("1m").expect("1m"),
                },
                tz: Tz::UTC,
                monitor: false,
                origin_thread: None,
            },
            anchor,
        )
        .await
        .expect("add");
    let mut seen = false;
    for _ in 0..50 {
        if !poster.keys().is_empty() {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        seen,
        "the runner posted the new plan within the rescan bound"
    );
    stop.send(()).expect("stop");
    tokio::time::timeout(Duration::from_secs(5), runner)
        .await
        .expect("the loop returns on shutdown")
        .expect("join");
    assert_eq!(poster.keys().len(), 1);
}

/// A poster whose post never returns, as a model turn that hangs.
#[derive(Default)]
struct BlockingPoster {
    called: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl crate::plan::tick::Poster for BlockingPoster {
    async fn post(
        &self,
        _assistant: &str,
        _text: &str,
        _thread: &crate::ask::ThreadRef,
    ) -> Result<String, String> {
        self.called.store(true, std::sync::atomic::Ordering::SeqCst);
        std::future::pending().await
    }
}

/// Critic fix 2: a shutdown during a post ends the loop at once, well under
/// the agent's 30 s `ExitTimeOut`; the claim is left to the retry path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_during_a_post_returns_at_once() {
    let root = tempfile::tempdir().expect("root");
    let home = root.path().join("demo-a");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::write(home.join("instructions.md"), "You help.\n").expect("md");
    PlanStore::at(home.join("stores").join("plans.jsonl"))
        .add(
            NewPlan {
                assistant: "demo-a".to_string(),
                title: "t".to_string(),
                instruction: "i".to_string(),
                rule: Rule::Every {
                    secs: parse_every("1m").expect("1m"),
                },
                tz: Tz::UTC,
                monitor: false,
                origin_thread: None,
            },
            Utc::now() - chrono::Duration::minutes(2),
        )
        .await
        .expect("add");
    let poster = Arc::new(BlockingPoster::default());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let runner = {
        let root = root.path().to_path_buf();
        let poster = Arc::clone(&poster);
        tokio::spawn(async move {
            let shutdown = async move {
                let _ = stopped.await;
            };
            run_loop(&root, poster.as_ref(), RESCAN, shutdown, |_| {}).await;
        })
    };
    for _ in 0..50 {
        if poster.called.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        poster.called.load(std::sync::atomic::Ordering::SeqCst),
        "the post started"
    );
    stop.send(()).expect("stop");
    tokio::time::timeout(Duration::from_secs(2), runner)
        .await
        .expect("the loop returns within 2 s of the shutdown")
        .expect("join");
}
