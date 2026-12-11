//! #12582: background retry rounds grow the probe budget past the startup cap.
//!
//! Why: a cold start slower than the 3x startup cap failed every background
//! round, because each round reused that cap and each timeout killed the child.
//! What: the `tests_9949` fakes with a `cold_start` the budget must cover.
//! Test: the tests below.

use super::*;

/// #12582 regression: a cold start slower than the startup cap (3x base,
/// 90 s) must eventually fit a background round's budget and swap to python.
/// Before the fix every background round reused the 90 s cap and the probe
/// never passed, so `drive` hit its bound.
#[tokio::test(start_paused = true)]
async fn background_retry_probe_budget_grows_until_a_slow_cold_start_fits() {
    let switchable = ort_switchable();
    let fake = ContendedBootstrap::failing_probes(0);
    *fake.cold_start.lock().expect("cold_start lock") = Some(Duration::from_secs(200));

    let promoted = drive(&switchable, &fake, 2).await;

    assert!(promoted.is_some(), "a swap hands back the live teardown");
    assert_eq!(switchable.active().kind, BackendKind::Python);
    assert_eq!(switchable.active().bootstrap, BootstrapState::Ready);
    let budgets = fake.budgets.lock().expect("budgets lock").clone();
    assert_eq!(
        &budgets[..2],
        &[BASE_BUDGET, 2 * BASE_BUDGET],
        "the foreground startup budget is unchanged"
    );
    assert!(
        budgets
            .last()
            .is_some_and(|b| *b >= Duration::from_secs(200)),
        "the winning round's budget must cover the cold start: {budgets:?}"
    );
}

/// #12582 Fail-Open check: a sidecar that never starts stops growing the
/// budget at the background ceiling (8x base) and stays `Retrying` on ort,
/// never `Ready`.
#[tokio::test(start_paused = true)]
async fn background_retry_probe_budget_stops_at_its_ceiling_and_stays_retrying() {
    let switchable = ort_switchable();
    let fake = ContendedBootstrap::failing_probes(0);
    *fake.cold_start.lock().expect("cold_start lock") = Some(Duration::MAX);
    spawn_drive(&switchable, &fake, 2);

    // Six hours of virtual time is 2 startup and 14 background attempts.
    tokio::time::sleep(Duration::from_secs(6 * 3600)).await;

    let budgets = fake.budgets.lock().expect("budgets lock").clone();
    assert!(budgets.len() > 10, "rounds kept running: {budgets:?}");
    assert_eq!(
        budgets.iter().max(),
        Some(&(8 * BASE_BUDGET)),
        "the budget grows to the ceiling and no further: {budgets:?}"
    );
    assert_eq!(budgets.last(), Some(&(8 * BASE_BUDGET)));
    assert_eq!(switchable.active().kind, BackendKind::Ort);
    assert_eq!(switchable.active().bootstrap, BootstrapState::Retrying);
    assert_eq!(
        fake.torn_down(),
        budgets.len(),
        "every failed child is torn down"
    );
    assert!(
        switchable
            .bootstrap_control()
            .shutdown(Duration::from_secs(5))
            .await
    );
}
