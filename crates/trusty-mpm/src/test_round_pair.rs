//! Two threads run lockstep rounds, and a dead thread fails the test instead of
//! hanging it (#12724).
//!
//! Why: a race test that aligns two threads with `std::sync::Barrier` and then
//! joins them one after the other hangs forever when one thread panics. The
//! survivor parks in its next `Barrier::wait`, the test thread parks in the
//! survivor's `join`, and the panic message is never printed. CI saw exactly
//! that in `a_concurrent_launch_merge_and_doctor_exclude_lose_neither_write`.
//!
//! What: [`run_two_party_rounds`] runs two named bodies for the same number of
//! rounds inside `std::thread::scope`. A round gate built on `Mutex` + `Condvar`
//! releases both parties together, as `Barrier` does, but each wait is bounded
//! and also returns when the peer has left. A drop guard marks a party as left
//! when it panics or stops waiting. The runner joins both parties and returns
//! `Err` naming each one that panicked or stopped, with the panic message.
//! Test: `tests::a_panicking_party_releases_its_peer_and_the_runner_names_the_panic`,
//! `tests::a_party_absent_past_the_budget_times_its_peer_out`,
//! `tests::both_parties_run_every_round_in_lockstep`.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Shared state of the round gate.
#[derive(Default)]
struct GateState {
    /// Parties waiting at the current round.
    arrived: usize,
    /// Count of completed rounds; a change releases the waiting party.
    generation: u64,
    /// The first party to leave, and whether it left by panicking.
    departed: Option<(&'static str, bool)>,
}

/// A two-party round barrier whose wait is bounded and abandonable.
struct RoundGate {
    state: Mutex<GateState>,
    released: Condvar,
    budget: Duration,
}

impl RoundGate {
    fn new(budget: Duration) -> Self {
        Self {
            state: Mutex::new(GateState::default()),
            released: Condvar::new(),
            budget,
        }
    }

    /// Wait for the peer at `round`.
    ///
    /// Returns `Ok` once both parties arrive. Returns `Err` when the peer has
    /// left, or when `budget` passes with the peer still absent.
    fn wait(&self, me: &'static str, round: usize) -> Result<(), String> {
        let deadline = Instant::now() + self.budget;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(departed) = state.departed {
            return Err(departed_message(me, round, departed));
        }
        state.arrived += 1;
        if state.arrived == 2 {
            state.arrived = 0;
            state.generation += 1;
            self.released.notify_all();
            return Ok(());
        }
        let generation = state.generation;
        loop {
            // The generation check comes first: a peer that arrived and then
            // panicked still released this round.
            if state.generation != generation {
                return Ok(());
            }
            if let Some(departed) = state.departed {
                return Err(departed_message(me, round, departed));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(format!(
                    "{me} waited {:?} at round {round} and its peer never arrived",
                    self.budget
                ));
            }
            state = self
                .released
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Record that `party` will not wait again, and wake its peer.
    fn leave(&self, party: &'static str, panicked: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.departed.is_none() {
            state.departed = Some((party, panicked));
        }
        self.released.notify_all();
    }
}

fn departed_message(me: &'static str, round: usize, departed: (&'static str, bool)) -> String {
    let (peer, panicked) = departed;
    let how = if panicked { "panicked" } else { "stopped" };
    format!("{me} stopped at round {round}: peer {peer} {how}")
}

/// Marks its party as left when the party's thread ends, by panic or return.
///
/// A party that returns normally has passed every round, so its peer never
/// waits again and the mark is inert.
struct LeaveOnDrop<'g> {
    gate: &'g RoundGate,
    party: &'static str,
}

impl Drop for LeaveOnDrop<'_> {
    fn drop(&mut self) {
        self.gate.leave(self.party, std::thread::panicking());
    }
}

/// Run one party: wait at the gate, then run `body(round)`, for every round.
fn drive<F: FnMut(usize)>(
    gate: &RoundGate,
    party: &'static str,
    rounds: usize,
    mut body: F,
) -> Result<(), String> {
    let _leave = LeaveOnDrop { gate, party };
    for round in 0..rounds {
        gate.wait(party, round)?;
        body(round);
    }
    Ok(())
}

/// The text of a panic payload, for the failure report.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

/// Run two named bodies in lockstep rounds; a dead party fails, never hangs.
///
/// Why: replaces the `Barrier` + sequential `join` shape, which hangs on a
/// panic and loses its message (#12724).
/// What: both bodies run `rounds` times on scoped threads, released together
/// at the start of each round. A party whose peer panicked or stopped returns
/// at once; a party whose peer stays away longer than `round_budget` returns
/// after that budget. Returns `Ok` when both parties finish every round;
/// otherwise `Err` naming each party that panicked or stopped, with the panic
/// message. A body that never returns still blocks its own join.
/// Test: `tests::a_panicking_party_releases_its_peer_and_the_runner_names_the_panic`,
/// `tests::a_party_absent_past_the_budget_times_its_peer_out`,
/// `tests::both_parties_run_every_round_in_lockstep`.
pub(crate) fn run_two_party_rounds<A, B>(
    rounds: usize,
    round_budget: Duration,
    a: (&'static str, A),
    b: (&'static str, B),
) -> Result<(), String>
where
    A: FnMut(usize) + Send,
    B: FnMut(usize) + Send,
{
    let gate = RoundGate::new(round_budget);
    let gate = &gate;
    let ((name_a, body_a), (name_b, body_b)) = (a, b);
    let (joined_a, joined_b) = std::thread::scope(|scope| {
        let party_a = scope.spawn(move || drive(gate, name_a, rounds, body_a));
        let party_b = scope.spawn(move || drive(gate, name_b, rounds, body_b));
        (party_a.join(), party_b.join())
    });
    let failures: Vec<String> = [(name_a, joined_a), (name_b, joined_b)]
        .into_iter()
        .filter_map(|(name, joined)| match joined {
            Ok(Ok(())) => None,
            Ok(Err(stopped)) => Some(stopped),
            Err(payload) => Some(format!("{name} panicked: {}", panic_message(&*payload))),
        })
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    use super::*;

    /// Run `f` on its own thread and fail the test if it has not returned
    /// within `limit`, so a hang shows up as a failure rather than a stuck job.
    fn within_watchdog<T: Send + 'static>(
        limit: Duration,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(limit)
            .expect("the round runner hung: a party is parked waiting for a dead peer")
    }

    /// #12724: the hang itself. The budget is far longer than the watchdog, so
    /// only the abandon path can release party a in time.
    #[test]
    fn a_panicking_party_releases_its_peer_and_the_runner_names_the_panic() {
        let outcome = within_watchdog(Duration::from_secs(5), || {
            run_two_party_rounds(
                64,
                Duration::from_secs(60),
                ("a", |_round| {}),
                ("b", |round| {
                    assert!(round != 2, "party b died at round {round}");
                }),
            )
        });
        let message = outcome.expect_err("a panicking party must fail the run");
        assert!(
            message.contains("b panicked: party b died at round 2"),
            "the report must carry b's panic message: {message}"
        );
        assert!(
            message.contains("a stopped at round 3: peer b panicked"),
            "the report must say where a stopped: {message}"
        );
    }

    /// A peer that is slow but alive does not hold the survivor past the
    /// budget, and the slow peer then stops at its own next wait.
    ///
    /// The assertions name no party and no round: on a loaded host either
    /// party can be the one descheduled past the budget, and either outcome is
    /// the contract (critic finding on #12724).
    #[test]
    fn a_party_absent_past_the_budget_times_its_peer_out() {
        let outcome = within_watchdog(Duration::from_secs(30), || {
            run_two_party_rounds(
                4,
                Duration::from_secs(1),
                ("a", |_round| {}),
                ("b", |round| {
                    if round == 1 {
                        std::thread::sleep(Duration::from_secs(4));
                    }
                }),
            )
        });
        let message = outcome.expect_err("an absent peer must fail the run");
        assert!(
            message.contains("waited 1s at round") && message.contains("its peer never arrived"),
            "the report must name the timeout: {message}"
        );
        assert!(
            message.contains("stopped at round") && message.contains(": peer "),
            "the slow party must stop rather than wait: {message}"
        );
    }

    /// The gate keeps `Barrier`'s contract: neither party runs more than one
    /// round ahead of the other, and both finish every round.
    #[test]
    fn both_parties_run_every_round_in_lockstep() {
        const ROUNDS: usize = 200;
        let counters = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let started = &counters;
        let body = move |me: usize| {
            move |round: usize| {
                started[me].fetch_add(1, Ordering::SeqCst);
                let peer = started[1 - me].load(Ordering::SeqCst);
                assert!(
                    (round..=round + 1).contains(&peer),
                    "party {me} at round {round} saw its peer at {peer} rounds"
                );
            }
        };
        run_two_party_rounds(
            ROUNDS,
            Duration::from_secs(30),
            ("a", body(0)),
            ("b", body(1)),
        )
        .expect("both parties finish");
        assert_eq!(counters[0].load(Ordering::SeqCst), ROUNDS);
        assert_eq!(counters[1].load(Ordering::SeqCst), ROUNDS);
    }
}
