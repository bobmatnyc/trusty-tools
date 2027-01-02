//! The device-code flows running in this process (Db3).
//!
//! Why: an assistant starts the device-code flow as a detached task. The ask
//! daemon exits when its spawner lets go and no connection is open, and that
//! exit ended the flow: the owner could approve the code and no token was
//! saved. The daemon must not count itself idle while a flow runs.
//! What: [`Flights`] counts running flows in a `watch` channel, so a waiter
//! that read the count never misses a later change. [`Flights::begin`] takes
//! a [`FlightGuard`] before the flow task is spawned; its `Drop` ends the
//! flight, panic or cancel. [`Flights::process`] is the one set a process's
//! keeper and its daemon share.
//! Test: `super::tests::keeper_tests::a_started_flow_is_a_flight_until_it_ends`,
//! `crate::ask::daemon::tests::the_daemon_stays_while_a_sign_in_flow_runs`.

use std::sync::{Arc, LazyLock};

use tokio::sync::watch;

/// The running flows of one process, or of one test.
#[derive(Debug)]
pub struct Flights {
    running: watch::Sender<usize>,
}

/// One running flow; dropping it ends the flight.
#[derive(Debug)]
pub struct FlightGuard(Arc<Flights>);

static PROCESS: LazyLock<Arc<Flights>> = LazyLock::new(Flights::new);

impl Flights {
    /// An empty set.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            running: watch::Sender::new(0),
        })
    }

    /// The set this process's keeper and daemon share.
    pub fn process() -> Arc<Self> {
        Arc::clone(&PROCESS)
    }

    /// Flows running now.
    pub fn running(&self) -> usize {
        *self.running.borrow()
    }

    /// Start one flight.
    pub fn begin(self: &Arc<Self>) -> FlightGuard {
        self.running.send_modify(|n| *n += 1);
        FlightGuard(Arc::clone(self))
    }

    /// A receiver of the count; `changed()` wakes on every start and end.
    pub fn subscribe(&self) -> watch::Receiver<usize> {
        self.running.subscribe()
    }
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        self.0.running.send_modify(|n| *n = n.saturating_sub(1));
    }
}
