//! Blocking filesystem work with a deadline and a bounded number of threads.
//!
//! Why (#13137): a read or walk in a stalled cloud-storage folder can block a
//! blocking-pool thread indefinitely. A deadline frees the caller, but the
//! thread stays stuck until the filesystem answers. Without a cap, repeated
//! stalls could fill tokio's blocking pool (512 threads) and stall every
//! `tokio::fs` call in the daemon.
//! What: [`run_bounded`] runs a closure on the blocking pool under an optional
//! deadline. [`run_with_slot`] also holds a semaphore permit inside the
//! closure until it returns, so at most the semaphore's size of such closures
//! exist at once, abandoned ones included. A caller that cannot get a permit
//! before its deadline times out without starting a thread.
//! Test: `slot_cap_holds_while_an_abandoned_read_runs`,
//! `stalled_walk_times_out_without_blocking_other_tasks`.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::Semaphore;

/// Most file reads (in flight or abandoned) at once, daemon-wide.
pub const READ_SLOTS: usize = 32;

static READ_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(READ_SLOTS)));

#[cfg(test)]
tokio::task_local! {
    /// Test seam: the read slots and deadline for reads made inside
    /// [`with_test_read_bounds`], so a test can hold every slot without
    /// starving reads in other tests.
    static TEST_READ_BOUNDS: (Arc<Semaphore>, Duration);
}

tokio::task_local! {
    /// #14513: held by every [`run_with_slot`] closure started in [`marked`].
    static MARK: Arc<()>;
}

/// Run `fut`; each closure it starts through [`run_with_slot`] holds `mark`.
///
/// Why (#14513): a caller whose read timed out must be able to tell whether
/// the abandoned closure still runs, and so still holds a slot.
/// What: when `fut` is done, a [`std::sync::Weak`] of `mark` is alive exactly
/// as long as such a closure is.
/// Test: `a_stuck_read_takes_one_slot_however_often_it_is_retried`.
pub(crate) async fn marked<F: std::future::Future>(mark: Arc<()>, fut: F) -> F::Output {
    MARK.scope(mark, fut).await
}

/// The semaphore that caps bounded file reads (the shared one outside tests).
pub fn read_slots() -> Arc<Semaphore> {
    #[cfg(test)]
    if let Ok(slots) = TEST_READ_BOUNDS.try_with(|(slots, _)| Arc::clone(slots)) {
        return slots;
    }
    Arc::clone(&READ_SEMAPHORE)
}

/// The deadline for a bounded read: `default` outside tests.
pub fn read_limit(default: Duration) -> Duration {
    #[cfg(test)]
    if let Ok(limit) = TEST_READ_BOUNDS.try_with(|(_, limit)| *limit) {
        return limit;
    }
    default
}

/// Test seam: run `fut` with its reads bounded by `slots` and `limit`.
#[cfg(test)]
pub(crate) async fn with_test_read_bounds<F: std::future::Future>(
    slots: Arc<Semaphore>,
    limit: Duration,
    fut: F,
) -> F::Output {
    TEST_READ_BOUNDS.scope((slots, limit), fut).await
}

/// Why a bounded closure returned no value.
pub enum BoundedError {
    /// The deadline passed; a started thread is abandoned.
    TimedOut(Duration),
    /// The closure panicked; the payload is for the caller to re-raise.
    Panicked(Box<dyn std::any::Any + Send + 'static>),
    /// The runtime is shutting down.
    Cancelled,
}

fn join_error(e: tokio::task::JoinError) -> BoundedError {
    match e.try_into_panic() {
        Ok(payload) => BoundedError::Panicked(payload),
        Err(_) => BoundedError::Cancelled,
    }
}

/// Run `f` on the blocking pool, waiting at most `limit` (`None`: no limit).
pub async fn run_bounded<T, F>(f: F, limit: Option<Duration>) -> Result<T, BoundedError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let task = tokio::task::spawn_blocking(f);
    let joined = match limit {
        Some(limit) => match tokio::time::timeout(limit, task).await {
            Ok(joined) => joined,
            Err(_) => return Err(BoundedError::TimedOut(limit)),
        },
        None => task.await,
    };
    joined.map_err(join_error)
}

/// Run `f` on the blocking pool holding a permit of `slots` until `f` returns.
///
/// What: the permit wait and the run share one `limit`. The permit moves into
/// the closure, so an abandoned closure keeps its slot until the filesystem
/// answers, which is what bounds the stuck threads.
/// Test: `slot_cap_holds_while_an_abandoned_read_runs`.
pub async fn run_with_slot<T, F>(
    slots: &Arc<Semaphore>,
    f: F,
    limit: Duration,
) -> Result<T, BoundedError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let slots = Arc::clone(slots);
    let mark = MARK.try_with(Arc::clone).ok();
    let run = async move {
        let permit = slots
            .acquire_owned()
            .await
            .map_err(|_| BoundedError::Cancelled)?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _mark = mark;
            f()
        })
        .await
        .map_err(join_error)
    };
    tokio::time::timeout(limit, run)
        .await
        .unwrap_or(Err(BoundedError::TimedOut(limit)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A stalled closure keeps its slot after its caller gave up, so with one
    /// slot the next caller times out without ever starting its closure.
    #[tokio::test]
    async fn slot_cap_holds_while_an_abandoned_read_runs() {
        let slots = Arc::new(Semaphore::new(1));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let first = run_with_slot(
            &slots,
            move || {
                let _ = release_rx.recv();
            },
            Duration::from_millis(100),
        )
        .await;
        assert!(matches!(first, Err(BoundedError::TimedOut(_))));

        let started = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&started);
        let second = run_with_slot(
            &slots,
            move || flag.store(true, Ordering::SeqCst),
            Duration::from_millis(100),
        )
        .await;
        assert!(matches!(second, Err(BoundedError::TimedOut(_))));
        assert!(
            !started.load(Ordering::SeqCst),
            "a closure started while the only slot was held"
        );

        let _ = release_tx.send(());
        let third = run_with_slot(&slots, || 7, Duration::from_secs(5)).await;
        assert!(matches!(third, Ok(7)), "the slot frees once the stall ends");
    }
}
