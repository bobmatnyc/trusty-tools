//! `tm wait` — the sanctioned in-turn wait primitive (#5843).
//!
//! Why: an agent has no guard-compliant way to wait for a long-running
//! background operation. Foreground `sleep` is rejected by the guards, and the
//! harness auto-backgrounds a foreground call near ~120s — so an agent facing a
//! measured 1h04m cold build ends its turn and loses the work. The fix is not a
//! longer sleep, which no ceiling can accommodate; it is polling a CONDITION in
//! bounded slices, so a wait of any length is spread over as many invocations as
//! it needs while every single invocation returns inside the ceiling.
//!
//! What — THE VERB SURFACE. One invocation polls the condition every
//! `--interval` seconds until one of three things happens, and reports which on
//! stdout as a single `tm-wait …` line:
//!
//! | exit | `status=` | meaning |
//! |------|-----------|---------|
//! | 0    | `met`     | terminal. The condition holds. |
//! | 75   | `pending` | NOT terminal. Re-run the IDENTICAL command. |
//! | 1    | `timeout` | terminal. The hard `--timeout` budget is exhausted. |
//! | 2    | `error`   | usage error, or a probe that failed repeatedly. |
//!
//! 75 is `EX_TEMPFAIL` from `sysexits`, chosen so "not done yet" can never be
//! confused with either success or the hard timeout. The `--timeout` budget
//! SPANS re-runs — it is recorded in a state file keyed by the condition and,
//! for `--for check`, the PR head SHA (#10668) — so re-issuing the command does
//! not reset the agent's own deadline, and a push starts a new one. The status
//! line carries `remaining=<secs>` and, when pending, the exact `rerun=` command.
//!
//! Test: the sibling `tests.rs`; `cli_parses_wait_*` in `tests_behavior_a_tests.rs`.

pub(crate) mod budget;
pub(crate) mod condition;
pub(crate) mod rate_limit;
// #11673: `--required-only` and `--watch` for `--for check`.
pub(crate) mod required;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

use anyhow::Context as _;

use crate::cli::{WaitArgs, WaitFor};
use budget::Budget;
use condition::{Condition, Poll};

/// Exit code: the condition holds (terminal).
pub(crate) const EXIT_MET: i32 = 0;
/// Exit code: the hard timeout was exhausted (terminal failure).
pub(crate) const EXIT_TIMEOUT: i32 = 1;
/// Exit code: usage error, or a probe that failed past its retry budget.
pub(crate) const EXIT_ERROR: i32 = 2;
/// Exit code: still pending — re-run the identical command (`EX_TEMPFAIL`).
pub(crate) const EXIT_PENDING: i32 = 75;

/// How many CONSECUTIVE probe errors are tolerated before giving up.
///
/// Why: a `gh` call can fail transiently (a dropped connection) and killing an
/// hour-long wait over one blip would be worse than the blip. But an error that
/// repeats is real — a missing binary, a deleted PR — and retrying it forever
/// would hide it.
/// What: the fourth consecutive failure ends the wait with `status=error`. A
/// shim rate-limit refusal is not counted here; see [`rate_limit`] (#10550).
/// Test: `loop_gives_up_after_repeated_probe_errors`.
const MAX_CONSECUTIVE_PROBE_ERRORS: u32 = 3;

/// Seconds without a poll after which a recorded budget is abandoned.
///
/// Why: an agent that walks away leaves a budget file behind. The next
/// identical wait must not inherit its exhausted deadline.
/// What: 10 minutes since the last poll, or ten intervals, whichever is longer.
/// Test: `budget_abandons_a_stale_record`.
const ABANDON_AFTER_SECS: u64 = 600;

/// A source of time, so the loop can be tested without sleeping.
///
/// Why: the still-pending and hard-timeout paths are the two outcomes that
/// matter most, and both are defined by elapsed time. A real clock would make
/// those tests either slow or flaky.
/// What: current unix seconds, and a blocking sleep.
/// Test: `FakeClock` in `tests.rs` drives every loop test.
pub(crate) trait Clock {
    /// Current unix time in seconds.
    fn now_unix(&self) -> u64;
    /// Block for `secs` seconds.
    fn sleep(&self, secs: u64);
}

/// The production [`Clock`].
///
/// Why: `tm wait` is a one-shot CLI that has nothing else to do while waiting,
/// so a plain blocking sleep is correct here even though `main` is async —
/// there is no other task on the runtime to starve.
/// What: `SystemTime` for the clock, `std::thread::sleep` for the nap.
/// Test: exercised by the live invocation, not by unit tests.
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> u64 {
        budget::now_unix()
    }
    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
}

/// The resolved, clamped budget knobs for one wait.
///
/// Why: `--interval` and `--slice` are the two flags an agent can get wrong in
/// a way that hurts someone else — a 0-second interval is a blind-poll storm
/// against GitHub, and a 600-second slice is exactly the ceiling this command
/// exists to stay under. Clamping them at resolve time means the loop never has
/// to defend itself.
/// What: the hard timeout, the poll spacing, and the single-invocation ceiling,
/// all already clamped.
/// Test: `plan_clamps_interval_to_the_verb_floor`, `plan_clamps_slice`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Hard timeout in seconds, spanning every re-run.
    pub(crate) timeout_s: u64,
    /// Seconds between polls.
    pub(crate) interval_s: u64,
    /// Seconds ONE invocation may block before reporting `pending`.
    pub(crate) slice_s: u64,
}

/// Smallest permitted single-invocation slice, in seconds.
const SLICE_MIN: u64 = 5;
/// Largest permitted single-invocation slice, in seconds.
///
/// Why: the harness allows a 600s foreground call at most, and a slice that
/// reaches for the whole of it leaves no room for the poll itself.
const SLICE_MAX: u64 = 500;
/// The resolved slice for `--slice 0`: no slice at all, so the hard deadline
/// is the only thing that ends a call.
///
/// Why: #12607 — a `run_in_background` call has no harness ceiling to stay
/// under. `u64::MAX` rather than `timeout_s` because a check wait's budget
/// restarts on a new head (#10668), which would move the deadline past a
/// slice that equalled the original timeout and bring exit 75 back.
/// Test: `slice_zero_blocks_to_the_deadline_without_pending`.
const SLICE_UNBOUNDED: u64 = u64::MAX;
/// Largest permitted hard timeout, in seconds (24h).
const TIMEOUT_MAX: u64 = 86_400;

impl WaitFor {
    /// This verb's default poll spacing, in seconds.
    ///
    /// Why: a local file or PID can be checked cheaply and often; a GitHub read
    /// costs an API call and settles on the order of minutes, so polling it
    /// every 5 seconds is pure waste.
    /// What: 5 for `run`/`file`, 20 for `check`.
    /// Test: `plan_uses_the_verb_default_interval`.
    fn default_interval(self) -> u64 {
        match self {
            WaitFor::Run | WaitFor::File => 5,
            WaitFor::Check => 20,
        }
    }

    /// The floor this verb's poll spacing is clamped to.
    ///
    /// Why: prevents a blind-poll storm. The GitHub floor is higher because the
    /// cost lands on someone else's rate limit.
    /// What: 1 for `run`/`file`, 10 for `check`.
    /// Test: `plan_clamps_interval_to_the_verb_floor`.
    fn interval_floor(self) -> u64 {
        match self {
            WaitFor::Run | WaitFor::File => 1,
            WaitFor::Check => 10,
        }
    }

    /// The `--for` value, for the status line.
    fn as_str(self) -> &'static str {
        match self {
            WaitFor::Run => "run",
            WaitFor::File => "file",
            WaitFor::Check => "check",
        }
    }
}

/// Resolve and clamp the budget knobs.
///
/// Why: see [`Plan`].
/// What: applies the verb's default interval when none was given, clamps the
/// interval to its floor, clamps the slice to `SLICE_MIN..=SLICE_MAX`, caps the
/// timeout at 24h, and never lets a slice exceed the whole timeout. A slice of
/// 0 resolves to [`SLICE_UNBOUNDED`].
/// Test: `plan_uses_the_verb_default_interval`,
/// `plan_clamps_interval_to_the_verb_floor`, `plan_clamps_slice`,
/// `slice_zero_blocks_to_the_deadline_without_pending`.
pub(crate) fn resolve_plan(args: &WaitArgs) -> anyhow::Result<Plan> {
    anyhow::ensure!(args.timeout > 0, "--timeout must be at least 1 second");
    let timeout_s = args.timeout.min(TIMEOUT_MAX);
    let interval_s = args
        .interval
        .unwrap_or_else(|| args.condition.default_interval())
        .max(args.condition.interval_floor());
    // #12607: 0 means no slice — block to the deadline (run_in_background only).
    let slice_s = if args.slice == 0 {
        SLICE_UNBOUNDED
    } else {
        args.slice.clamp(SLICE_MIN, SLICE_MAX).min(timeout_s)
    };
    Ok(Plan {
        timeout_s,
        interval_s,
        slice_s,
    })
}

/// Which of the four terminal-or-not states a wait ended in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    /// The condition holds.
    Met,
    /// Not yet — re-run the identical command.
    Pending,
    /// The hard timeout is exhausted.
    Timeout,
    /// The probe failed past its retry budget.
    Error,
}

impl Status {
    /// The `status=` token on the stdout line.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Status::Met => "met",
            Status::Pending => "pending",
            Status::Timeout => "timeout",
            Status::Error => "error",
        }
    }

    /// The process exit code carrying this status.
    pub(crate) fn exit_code(self) -> i32 {
        match self {
            Status::Met => EXIT_MET,
            Status::Pending => EXIT_PENDING,
            Status::Timeout => EXIT_TIMEOUT,
            Status::Error => EXIT_ERROR,
        }
    }

    /// Whether this status ends the wait for good.
    pub(crate) fn is_terminal(self) -> bool {
        !matches!(self, Status::Pending)
    }
}

/// How one invocation ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// The status token.
    pub(crate) status: Status,
    /// Human-readable reason, quoted onto the status line.
    pub(crate) detail: String,
}

/// Poll `cond` until it is met, the slice ends, or the budget is exhausted.
///
/// Why: this is the whole primitive. Everything else is argument handling.
/// What: polls, then decides in a fixed order — met wins over expired, expired
/// wins over slice-exhausted — sleeping `min(interval, remaining budget,
/// remaining slice)` between polls so a nap can never overshoot either
/// boundary. `budget.polls` and `budget.updated_at` are advanced in place so
/// the caller can persist them whatever the outcome.
///
/// #7956: the slice is a real ceiling on the INVOCATION, not just on the naps.
/// Two things enforce that. Each poll is handed the time left before the
/// ceiling, so a probe that cannot answer by then errors instead of blocking;
/// and a nap that lands on the ceiling returns `pending` rather than starting
/// one more poll the wait has no budget for. Without either, a stalled `gh`
/// read carried the invocation past whatever ran it and the process was
/// SIGKILLed — exit 137, which is none of the four documented statuses.
///
/// #10550: a probe error carrying the gh shim's rate-limit line is counted
/// apart from the generic error budget, in `budget.rate_limited_streak`, so the
/// streak carries across slices. An `Ok` poll or a generic error resets it.
/// The next nap waits for the reset (or backs off exponentially) and is still
/// clamped to the slice and the deadline; the fifth refusal in a row is an
/// error. `Met` comes only from an `Ok` poll.
///
/// #10668: after every `Ok` poll the head SHA it read goes to
/// [`Budget::observe_head`], so a poll that sees a new head restarts the budget
/// before the expiry check runs.
/// Test: `loop_returns_met_on_first_poll`, `loop_returns_pending_at_slice_end`,
/// `rerun_on_a_new_head_starts_a_fresh_budget`,
/// `loop_returns_timeout_when_budget_exhausted`,
/// `loop_gives_up_after_repeated_probe_errors`,
/// `loop_recovers_from_a_transient_probe_error`,
/// `loop_bounds_each_poll_to_the_time_left_in_the_slice`,
/// `loop_never_starts_a_poll_it_has_no_slice_for`,
/// `loop_backs_off_to_the_reset_on_a_rate_limited_probe`,
/// `loop_backs_off_exponentially_when_the_reset_is_unknown`,
/// `rate_limit_exhaustion_errors_not_met`,
/// `a_short_window_refusal_is_not_reported_as_the_primary_limit`,
/// `loop_rate_limit_sleep_never_extends_the_hard_deadline`,
/// `loop_reports_pending_with_the_rate_limit_when_a_slice_ends_in_a_backoff`,
/// `rate_limit_streak_spans_slices_and_errors_on_the_fifth_refusal`,
/// `rate_limit_streak_and_generic_errors_interact_as_documented`.
pub(crate) fn poll_until<C: Condition + ?Sized, K: Clock>(
    cond: &C,
    plan: &Plan,
    budget: &mut Budget,
    clock: &K,
) -> anyhow::Result<Outcome> {
    let slice_end = clock.now_unix().saturating_add(plan.slice_s);
    let mut consecutive_errors = 0u32;
    // Deliberately uninitialised: every path that reaches a read assigns it
    // first, so the compiler — not a placeholder string — proves it is set.
    let mut detail: String;

    loop {
        let started = clock.now_unix();
        budget.polls += 1;
        budget.updated_at = started;

        // #7956: the poll gets the time that is actually left — before the
        // slice ceiling, and before the hard deadline. Never zero: a poll with
        // no budget at all could only fail.
        let poll_budget = std::time::Duration::from_secs(
            slice_end
                .saturating_sub(started)
                .min(budget.remaining(started))
                .max(1),
        );
        let mut rate_limited = None;
        let polled = cond.poll(poll_budget);
        if polled.is_ok() {
            // #10668: a new head is a new CI run; it gets a fresh budget.
            budget.observe_head(cond.head().as_deref(), started);
        }
        match polled {
            Ok(Poll::Met(d)) => {
                budget.rate_limited_streak = 0;
                return Ok(Outcome {
                    status: Status::Met,
                    detail: d,
                });
            }
            Ok(Poll::Pending(d)) => {
                consecutive_errors = 0;
                budget.rate_limited_streak = 0;
                detail = d;
            }
            Err(e) => match rate_limit::classify(&e) {
                // #10550: a shim refusal backs off; it neither spends nor
                // resets the generic error budget. Its streak lives in the
                // budget, so it carries across slices.
                Some(hit) => {
                    budget.rate_limited_streak += 1;
                    let consecutive_rate_limited = budget.rate_limited_streak;
                    // #11233: name the limit the shim named; "primary" only for its primary line.
                    let limit = rate_limit::limit_name(&e);
                    if consecutive_rate_limited >= rate_limit::MAX_CONSECUTIVE_RATE_LIMITED {
                        return Err(e.context(format!(
                            "GitHub's {limit} refused the probe \
                             {consecutive_rate_limited} polls in a row"
                        )));
                    }
                    detail = format!(
                        "GitHub {limit} (refusal {consecutive_rate_limited}), backing off: {e}"
                    );
                    rate_limited = Some(hit);
                }
                None => {
                    budget.rate_limited_streak = 0;
                    consecutive_errors += 1;
                    if consecutive_errors > MAX_CONSECUTIVE_PROBE_ERRORS {
                        return Err(e.context(format!(
                            "condition probe failed {consecutive_errors} times in a row"
                        )));
                    }
                    detail = format!("probe error {consecutive_errors}, retrying: {e}");
                }
            },
        }

        let now = clock.now_unix();
        if budget.expired(now) {
            return Ok(Outcome {
                status: Status::Timeout,
                detail,
            });
        }
        if now >= slice_end {
            return Ok(Outcome {
                status: Status::Pending,
                detail,
            });
        }
        // #10550: a backoff is clamped like any nap, so it never extends the
        // slice or the hard deadline.
        let wait = rate_limited.map_or(plan.interval_s, |hit| {
            rate_limit::backoff_secs(hit, now, plan.interval_s, budget.rate_limited_streak)
        });
        let nap = wait
            .min(budget.remaining(now))
            .min(slice_end.saturating_sub(now))
            .max(1);
        clock.sleep(nap);
        // #7956: the nap is capped AT the ceiling, so waking on it and polling
        // once more is how every invocation used to return after its slice
        // rather than inside it. Re-decide here, in the same precedence order.
        let now = clock.now_unix();
        if budget.expired(now) {
            return Ok(Outcome {
                status: Status::Timeout,
                detail,
            });
        }
        if now >= slice_end {
            return Ok(Outcome {
                status: Status::Pending,
                detail,
            });
        }
    }
}

/// Render the single machine-readable stdout line.
///
/// Why: the agent re-running this command reads ONE line. It has to carry
/// everything a decision needs — whether to re-run, how much budget is left,
/// and what to re-run — without the agent parsing prose.
/// What: `tm-wait status=… for=… elapsed=… remaining=… polls=… detail="…"`,
/// plus `note="…"` and `rerun="…"` when the status is `pending`. Inner double quotes in the
/// detail become single quotes so the line always parses as five bare
/// `key=value` pairs followed by quoted fields.
/// Test: `status_line_carries_remaining_budget`, `status_line_quotes_detail`.
pub(crate) fn status_line(
    outcome: &Outcome,
    verb: WaitFor,
    budget: &Budget,
    now: u64,
    rerun: &str,
    slice_s: u64,
) -> String {
    let detail = outcome.detail.replace('"', "'").replace('\n', " ");
    let mut line = format!(
        "tm-wait status={} for={} elapsed={} remaining={} polls={} detail=\"{}\"",
        outcome.status.as_str(),
        verb.as_str(),
        budget.elapsed(now),
        budget.remaining(now),
        budget.polls,
        detail
    );
    if outcome.status == Status::Pending {
        // #10339: say plainly that the SLICE ended, not the timeout, so a
        // caller does not read exit 75 as a failure.
        line.push_str(&format!(
            " note=\"{}\" rerun=\"{rerun}\"",
            pending_note(slice_s, budget.remaining(now), budget.timeout_s)
        ));
    }
    line
}

/// The plain-language explanation carried by a `pending` line.
///
/// Why: #10339 — exit 75 after one slice was read as a timeout or a failure.
/// What: names the slice that elapsed, the budget left, and the two ways to
/// continue: re-run the `rerun=` command, or raise `--slice` up to `SLICE_MAX`.
/// Test: `status_line_pending_note_says_the_slice_ended`.
fn pending_note(slice_s: u64, remaining_s: u64, timeout_s: u64) -> String {
    format!(
        "the {slice_s}s slice ended before the {timeout_s}s --timeout; this is not a timeout or a failure, {remaining_s}s of the budget remain. Re-run the command in rerun= (or pass --slice <n>, up to {SLICE_MAX})"
    )
}

/// Rebuild the exact command an agent should re-issue.
///
/// Why: "re-run the identical command" is the contract, and an agent that
/// retypes it from memory will drift — dropping `--timeout` silently restarts
/// the deadline. Printing the canonical form removes the guesswork.
///
/// #8120: the budget knobs come from the RESOLVED [`Plan`], not from the raw
/// `args`. [`resolve_plan`] clamps `--slice` to `SLICE_MIN..=SLICE_MAX` and
/// `--timeout` to `TIMEOUT_MAX`, so echoing the raw value printed a command
/// that does not reproduce the invocation that printed it — the caller who
/// asked for `--slice 540` was told to re-run `--slice 540` while the run
/// itself used 500, and nothing said the value had been clamped. The selector
/// flags still come from `args`: they ARE what the caller passed, and the plan
/// does not carry them.
/// What: the flags this invocation actually used, in a fixed order. `--reset`
/// is deliberately NOT reproduced: re-running with it would wipe the budget the
/// pending line just reported. `--interval` is emitted only when the caller
/// passed one, so the default path's line is unchanged.
/// Test: `rerun_command_reproduces_the_selector`,
/// `rerun_command_never_repeats_reset`,
/// `rerun_command_echoes_a_non_default_slice`,
/// `rerun_command_echoes_the_clamped_slice_and_timeout`.
pub(crate) fn rerun_command(args: &WaitArgs, plan: &Plan) -> String {
    let mut parts = vec![
        "tm wait".to_string(),
        format!("--for {}", args.condition.as_str()),
    ];
    if let Some(pid) = args.pid {
        parts.push(format!("--pid {pid}"));
    }
    if let Some(h) = &args.handle {
        parts.push(format!("--handle {}", h.display()));
    }
    if let Some(p) = &args.path {
        parts.push(format!("--path {}", p.display()));
    }
    if let Some(c) = &args.contains {
        parts.push(format!("--contains {c:?}"));
    }
    if let Some(pr) = args.pr {
        parts.push(format!("--pr {pr}"));
    }
    if let Some(r) = &args.repo {
        parts.push(format!("--repo {r}"));
    }
    if args.allow_empty_checks {
        parts.push("--allow-empty-checks".to_string());
    }
    if args.required_only {
        parts.push("--required-only".to_string());
    }
    if args.watch {
        parts.push("--watch".to_string());
    }
    if let Some(o) = &args.owner {
        parts.push(format!("--owner {o}"));
    }
    parts.push(format!("--timeout {}", plan.timeout_s));
    if args.interval.is_some() {
        parts.push(format!("--interval {}", plan.interval_s));
    }
    // #12607: echo the unbounded slice as the `0` that asked for it.
    let slice = if plan.slice_s == SLICE_UNBOUNDED {
        0
    } else {
        plan.slice_s
    };
    parts.push(format!("--slice {slice}"));
    if let Some(d) = &args.state_dir {
        parts.push(format!("--state-dir {}", d.display()));
    }
    parts.join(" ")
}

/// Drive one `tm wait` invocation to its exit code.
///
/// Why: every outcome — including a usage error — has to leave through a
/// documented exit code, so the caller never has to distinguish "the wait
/// failed" from "the command was wrong" by reading prose. Exiting here rather
/// than returning a `Result` to `main` is what makes that guarantee hold.
/// What: resolves the plan and condition (usage errors exit 2), loads or starts
/// the cross-invocation budget, runs [`poll_until`], persists the budget on
/// `pending` and clears it on a terminal outcome, prints the status line, and
/// exits.
/// Test: the pieces are unit-tested individually; the whole path is exercised
/// live (see the `tm wait --for file` evidence on PR for #5843).
pub(crate) fn run(args: WaitArgs) -> ! {
    let code = match run_inner(&args) {
        Ok(code) => code,
        Err(e) => {
            let outcome = Outcome {
                status: Status::Error,
                detail: format!("{e:#}"),
            };
            let spent = Budget {
                spec: condition::spec(&args),
                started_at: 0,
                updated_at: 0,
                polls: 0,
                timeout_s: 0,
                rate_limited_streak: 0,
                head: None,
            };
            println!(
                "{}",
                status_line(&outcome, args.condition, &spent, 0, "", 0)
            );
            eprintln!("tm wait: {e:#}");
            EXIT_ERROR
        }
    };
    std::process::exit(code)
}

/// The fallible body of [`run`], split out so every error leaves one way.
fn run_inner(args: &WaitArgs) -> anyhow::Result<i32> {
    let plan = resolve_plan(args)?;
    required::validate(args)?;
    let cond = condition::build(args)?;

    let spec = condition::spec(args);
    let dir = args
        .state_dir
        .clone()
        .unwrap_or_else(budget::default_state_dir);
    let state_path = budget::path_for(&dir, &spec);
    if args.reset {
        budget::clear(&state_path);
    }

    let clock = SystemClock;
    let now = clock.now_unix();
    let abandon_after = ABANDON_AFTER_SECS.max(plan.interval_s.saturating_mul(10));
    let mut budget = budget::load_or_start(&state_path, &spec, plan.timeout_s, now, abandon_after);
    // #11673: `--watch` registers once, on the wait's first invocation.
    if args.watch && budget.polls == 0 {
        eprintln!("{}", required::register_watch(args)?);
    }

    let outcome = poll_until(cond.as_ref(), &plan, &mut budget, &clock)?;
    let end = clock.now_unix();

    if outcome.status.is_terminal() {
        budget::clear(&state_path);
    } else {
        budget::save(&state_path, &budget).context("cannot persist the wait budget")?;
    }

    println!(
        "{}",
        status_line(
            &outcome,
            args.condition,
            &budget,
            end,
            &rerun_command(args, &plan),
            plan.slice_s
        )
    );
    Ok(outcome.status.exit_code())
}
