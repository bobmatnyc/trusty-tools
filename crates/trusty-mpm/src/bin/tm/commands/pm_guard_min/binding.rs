//! The process-bound Architect check rule 1 consults for a trusty launchd job
//! plist (#12420).
//!
//! Why: owner decision on #12309 — the bound Architect may write tm's own job
//! plists, as the user can; the stamp-based `GuardEnv::architect` is an
//! environment claim and must not grant it.
//! What: [`Binding`] runs the identity check at most once per hook call, and
//! only when rule 1 has a trusty job plist hit to clear, since the live check
//! spawns `ps`. [`Binding::live`] runs `architect_main_thread`, the one
//! identity predicate of the trust-anchor floor.
//! FAIL-CLOSED: every error is `Err`, and `Err` keeps the refusal; a panic in
//! the check is caught by `decide` and refused.
//! Test: `rules_launchd_tests.rs`.

use std::cell::OnceCell;
use std::rc::Rc;

use serde_json::Value;
use trusty_mpm::core::config::MpmConfig;

use crate::commands::pm_guard_architect_reason::architect_main_thread;
use crate::commands::pm_guard_trust_anchor::HookEnv;

/// The closure a [`Binding`] runs.
type CheckFn = dyn Fn() -> Result<(), String>;

/// Whether this call is the bound Architect's main thread, checked lazily.
///
/// Why/What: see the module doc. `Err` names the identity check that failed.
/// Test: `the_bound_architect_may_write_a_trusty_launch_agent_12420`,
/// `a_binding_error_keeps_the_trusty_launch_agent_refused_12420`.
#[derive(Clone)]
pub(crate) struct Binding {
    check: Rc<CheckFn>,
    verdict: Rc<OnceCell<Result<(), String>>>,
}

impl Binding {
    /// A binding running `check` on first use.
    pub(crate) fn new(check: impl Fn() -> Result<(), String> + 'static) -> Self {
        Self {
            check: Rc::new(check),
            verdict: Rc::new(OnceCell::new()),
        }
    }

    /// The check for a live hook call: [`architect_main_thread`] over `payload`
    /// and the ambient process inputs.
    pub(crate) fn live(payload: &Value) -> Self {
        let payload = payload.clone();
        Self::new(move || {
            architect_main_thread(&payload, &HookEnv::ambient(), MpmConfig::load_default)
                .map_err(|why| why.to_string())
        })
    }

    /// No binding: always `Err`; the default the tests build a session with.
    #[cfg(test)]
    pub(crate) fn unbound() -> Self {
        Self::new(|| Err("no Architect binding was supplied".to_owned()))
    }

    /// The verdict, computed on the first call.
    pub(crate) fn check(&self) -> Result<(), String> {
        self.verdict.get_or_init(|| (self.check)()).clone()
    }
}

impl std::fmt::Debug for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Binding")
    }
}
