//! #9779: `tm architect serve`'s event loop over a recording cycle.
//!
//! Every watched path is a tempdir; nothing touches a live inbox.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use trusty_architect::serve::{
    CYCLE_PANIC, Event, FileWatch, ServeLoop, ServeOptions, ServeStats, Trigger, WatchRoot,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
type Seen = Arc<Mutex<Vec<(Trigger, Option<String>, Instant)>>>;

fn opts(debounce_ms: u64, tick_ms: u64) -> ServeOptions {
    ServeOptions {
        debounce: Duration::from_millis(debounce_ms),
        tick: Duration::from_millis(tick_ms),
        min_gap: Duration::ZERO,
        scan_every: Duration::from_millis(20),
        once: false,
    }
}

/// One loop run: `act` runs on this thread while the loop runs on another;
/// then the stop flag is set. Returns the stats and each cycle's trigger,
/// its `fault` detail (when given) and start time.
fn run_loop(
    opts: ServeOptions,
    files: Option<FileWatch>,
    fault: &str,
    cycle_extra: impl FnMut(u64) + Send,
    act: impl FnOnce(&Sender<Event>, &Seen),
) -> (ServeStats, Vec<(Trigger, Option<String>, Instant)>) {
    let (tx, rx) = channel();
    run_loop_on(rx, opts, files, fault, cycle_extra, |seen| act(&tx, seen))
}

/// [`run_loop`] over a caller-made event receiver, so a test can hold the
/// sender of a rendezvous channel ([`loop_is_waiting`]).
fn run_loop_on(
    rx: Receiver<Event>,
    opts: ServeOptions,
    files: Option<FileWatch>,
    fault: &str,
    cycle_extra: impl FnMut(u64) + Send,
    act: impl FnOnce(&Seen),
) -> (ServeStats, Vec<(Trigger, Option<String>, Instant)>) {
    let stop = AtomicBool::new(false);
    let seen: Seen = Arc::default();
    let stats = std::thread::scope(|s| {
        let seen2 = Arc::clone(&seen);
        let stop = &stop;
        let mut extra = cycle_extra;
        let h = s.spawn(move || {
            let log = |_: &str| {};
            let mut lp = ServeLoop {
                opts,
                stop,
                files,
                tmux: None,
                events: Some(rx),
                log: &log,
            };
            let mut n = 0;
            lp.run(&mut |trigger, faults| {
                let f = faults.get(fault).map(str::to_owned);
                if let Ok(mut v) = seen2.lock() {
                    v.push((trigger, f, Instant::now()));
                }
                n += 1;
                extra(n);
                Ok(())
            })
        });
        act(&seen);
        stop.store(true, Ordering::SeqCst);
        h.join()
    });
    let stats = stats.ok().and_then(Result::ok).unwrap_or_default();
    let seen = seen.lock().map(|v| v.clone()).unwrap_or_default();
    (stats, seen)
}

fn wait_for(seen: &Seen, pred: impl Fn(&[(Trigger, Option<String>, Instant)]) -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if seen.lock().is_ok_and(|v| pred(&v)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// #12338: true once the loop takes a no-op `Clear` from the zero-capacity
/// channel `tx`, so it waits in its main loop, past the post-start baseline
/// scan; false after 3 s or when the loop is gone.
fn loop_is_waiting(tx: &SyncSender<Event>) -> bool {
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        match tx.try_send(Event::Clear("barrier".to_owned())) {
            Ok(()) => return true,
            Err(TrySendError::Full(_)) => std::thread::sleep(Duration::from_millis(1)),
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
    false
}

fn inbox_watch(dir: &Path) -> FileWatch {
    FileWatch::new(vec![WatchRoot::inbox(dir, Vec::new())])
}

fn events(seen: &[(Trigger, Option<String>, Instant)]) -> usize {
    seen.iter().filter(|c| c.0 == Trigger::Events).count()
}

/// One inbox append starts one cycle, after the debounce and well before
/// the tick.
#[test]
fn inbox_write_triggers_one_cycle_within_debounce() -> TestResult {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("events.jsonl"), "")?;
    let mut wrote = None;
    let (_, seen) = run_loop(
        opts(300, 30_000),
        Some(inbox_watch(dir.path())),
        "",
        |_| {},
        |_, seen| {
            wait_for(seen, |v| !v.is_empty());
            std::thread::sleep(Duration::from_millis(100));
            wrote = Some(Instant::now());
            let _ = fs::write(dir.path().join("events.jsonl"), "{\"e\":1}\n");
            wait_for(seen, |v| events(v) >= 1);
            std::thread::sleep(Duration::from_millis(400));
        },
    );
    assert_eq!(seen.first().map(|c| c.0), Some(Trigger::Start));
    assert_eq!(events(&seen), 1, "{seen:?}");
    let at = seen.iter().find(|c| c.0 == Trigger::Events).map(|c| c.2);
    let lag = at.zip(wrote).map(|(at, w)| at.duration_since(w));
    assert!(
        lag.is_some_and(|d| d >= Duration::from_millis(250) && d < Duration::from_millis(1000)),
        "{lag:?}"
    );
    Ok(())
}

/// Ten writes inside one debounce window are one cycle.
///
/// #12338: the window opens at the first scan that sees a write, and later
/// writes only join it (`Pacer::event`), so the ten writes share one window
/// only if the writer finishes them within one debounce. Under load the
/// writer's sleeps stretched past it and a late write started a second
/// cycle. The burst now starts behind a rendezvous barrier, so the
/// post-start baseline scan cannot absorb it; a trial whose measured burst
/// is not shorter than half the debounce (500 ms of 1000 ms; the burst
/// measured 240-310 ms on an idle Mac) did not set up the case and is
/// re-run; the cycle is awaited by condition. The other half is margin: the
/// loop reads the clock before its scan (`ServeLoop::run`), so a stall there
/// opens the window before the first write.
#[test]
fn burst_of_inbox_writes_is_one_cycle() -> TestResult {
    const DEBOUNCE_MS: u64 = 1000;
    const TRIALS: usize = 5;
    let debounce = Duration::from_millis(DEBOUNCE_MS);
    for trial in 1..=TRIALS {
        let dir = tempfile::tempdir()?;
        let (tx, rx) = sync_channel(0);
        let mut burst = None;
        let (_, seen) = run_loop_on(
            rx,
            opts(DEBOUNCE_MS, 30_000),
            Some(inbox_watch(dir.path())),
            "",
            |_| {},
            |seen| {
                if !loop_is_waiting(&tx) {
                    return;
                }
                let first = Instant::now();
                for i in 0..10 {
                    if i > 0 {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    let _ = fs::write(dir.path().join(format!("m{i}.json")), "{}");
                }
                burst = Some((first, Instant::now()));
                wait_for(seen, |v| events(v) >= 1);
                // A split's second cycle starts one debounce and one scan later.
                std::thread::sleep(debounce + Duration::from_millis(200));
            },
        );
        let Some((first, last)) = burst else {
            return Err("the serve loop never reached its event wait".into());
        };
        if last.duration_since(first) >= debounce / 2 {
            eprintln!("trial {trial}: burst took {:?}; re-run", last - first);
            continue;
        }
        assert_eq!(events(&seen), 1, "{seen:?}");
        let at = seen.iter().find(|c| c.0 == Trigger::Events).map(|c| c.2);
        assert!(
            at.is_some_and(|at| at >= last),
            "cycle before the last write: {seen:?}"
        );
        return Ok(());
    }
    Err(
        format!("no trial of {TRIALS} wrote the burst within half the {debounce:?} debounce")
            .into(),
    )
}

/// A cycle's own inbox writes are the new baseline, not an event.
#[test]
fn cycle_own_writes_start_no_cycle() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("alerts.jsonl");
    let (_, seen) = run_loop(
        opts(100, 30_000),
        Some(inbox_watch(dir.path())),
        "",
        |n| {
            let _ = fs::write(&path, format!("{n}\n"));
        },
        |_, _| std::thread::sleep(Duration::from_millis(800)),
    );
    assert_eq!(seen.len(), 1, "start cycle only: {seen:?}");
    Ok(())
}

/// An append to a hot transcript is an event.
#[test]
fn transcript_append_is_an_event() -> TestResult {
    let dir = tempfile::tempdir()?;
    let project = dir.path().join("-Users-x-proj");
    fs::create_dir_all(&project)?;
    let t = project.join("abc.jsonl");
    fs::write(&t, "{}\n")?;
    let watch = FileWatch::new(vec![WatchRoot::transcripts(dir.path())]);
    let (_, seen) = run_loop(
        opts(100, 30_000),
        Some(watch),
        "",
        |_| {},
        |_, seen| {
            wait_for(seen, |v| !v.is_empty());
            std::thread::sleep(Duration::from_millis(50));
            let _ = fs::write(&t, "{}\n{}\n");
            wait_for(seen, |v| events(v) >= 1);
        },
    );
    assert_eq!(events(&seen), 1, "{seen:?}");
    Ok(())
}

/// With no event the tick still runs cycles.
#[test]
fn tick_fires_with_no_events() {
    let (stats, seen) = run_loop(
        opts(100, 150),
        None,
        "",
        |_| {},
        |_, _| std::thread::sleep(Duration::from_millis(700)),
    );
    assert!(stats.ticks >= 3, "{stats:?}");
    assert_eq!(events(&seen), 0);
}

/// A watch root that cannot be read is a fault at start, carried into
/// every cycle, while the tick keeps cycling.
#[test]
fn watch_root_that_is_not_a_directory_is_a_fault() -> TestResult {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("inbox");
    fs::write(&file, "not a dir")?;
    let (stats, seen) = run_loop(
        opts(100, 150),
        Some(inbox_watch(&file)),
        "watch-inbox",
        |_| {},
        |_, _| std::thread::sleep(Duration::from_millis(600)),
    );
    assert!(stats.ticks >= 2, "{stats:?}");
    assert!(
        seen.iter()
            .all(|c| c.1.as_deref().is_some_and(|d| d.contains("cannot read"))),
        "{seen:?}"
    );
    Ok(())
}

/// A source fault event starts a cycle that carries it; a clear drops it.
#[test]
fn fault_event_is_carried_until_cleared() {
    let (_, seen) = run_loop(
        opts(50, 30_000),
        None,
        "tmux-s1",
        |_| {},
        |tx, seen| {
            wait_for(seen, |v| !v.is_empty());
            let fault = Event::Fault {
                kind: "tmux-s1".to_owned(),
                detail: "down 30s".to_owned(),
            };
            let _ = tx.send(fault);
            wait_for(seen, |v| v.len() >= 2);
            let _ = tx.send(Event::Clear("tmux-s1".to_owned()));
            let _ = tx.send(Event::Changed("tmux:s1".to_owned()));
            wait_for(seen, |v| v.len() >= 3);
        },
    );
    let carried: Vec<Option<&str>> = seen.iter().map(|c| c.1.as_deref()).collect();
    assert_eq!(carried, [None, Some("down 30s"), None], "{seen:?}");
}

/// A panicking cycle is caught; the next cycle carries `cycle-panic`, the
/// one after does not, and the loop keeps going.
#[test]
fn panicking_cycle_is_alerted_and_the_loop_continues() {
    let (stats, seen) = run_loop(
        opts(50, 100),
        None,
        CYCLE_PANIC,
        |n| {
            if n == 2 {
                panic!("boom");
            }
        },
        |_, seen| wait_for(seen, |v| v.len() >= 5),
    );
    assert_eq!(stats.panics, 1, "{stats:?}");
    let carried: Vec<bool> = seen.iter().take(4).map(|c| c.1.is_some()).collect();
    assert_eq!(carried, [false, false, true, false], "{seen:?}");
    assert!(seen[2].1.as_deref().is_some_and(|d| d.contains("boom")));
}

/// #9779 review: continuous events for 1.2 s with a 300 ms least gap run at
/// most ceil(1200 / 300) + 1 event cycles. Red with no gap (about one per
/// debounce).
#[test]
fn busy_events_keep_the_least_gap() {
    let gap = Duration::from_millis(300);
    let window = Duration::from_millis(1200);
    let (_, seen) = run_loop(
        ServeOptions {
            min_gap: gap,
            ..opts(10, 30_000)
        },
        None,
        "",
        |_| {},
        |tx, seen| {
            wait_for(seen, |v| !v.is_empty());
            let end = Instant::now() + window;
            while Instant::now() < end {
                let _ = tx.send(Event::Changed("tmux:s1".to_owned()));
                std::thread::sleep(Duration::from_millis(10));
            }
        },
    );
    let bound = window.as_millis().div_ceil(gap.as_millis()) + 1;
    let n = events(&seen) as u128;
    assert!((2..=bound).contains(&n), "{n} not in 2..={bound}: {seen:?}");
}
