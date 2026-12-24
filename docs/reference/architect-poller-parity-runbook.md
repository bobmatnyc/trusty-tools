# Architect poller parity runbook

This runbook covers the shadow measurement that comes before the poller cutover (#12301). It also covers the cutover and rollback drill. The scheduler stays in shadow throughout: nothing here moves the wake duty unless you run `cutover` yourself.

`<architect-dir>` is the Architect project directory. `<evidence-file>` is where you keep the report for the owner.

## 1. Start order

1. Start the Python poller in shadow mode first, the way the Architect runs it today.
2. Then start the scheduler in shadow mode:

   ```bash
   trusty-architect-sched daemon --root <architect-dir>
   ```

   Shadow is the default. The mode lives in `local/meta/cutover.json`; an absent file means shadow. Confirm with `trusty-architect-sched status --root <architect-dir>`.

The live Python poller is required. The B (state) rows compare the Rust state with the live `poll-state.json`, and a live state that is not fresh leaves the cycle not compared. The A (alert) rows compare the Rust alerts with the live `alerts.jsonl`. Without the live poller, a stale `poll-state.json` leaves every B row not compared, and a missing one makes every B row differ; an A row is not compared or differs. A differed cycle fails its row, and more than 5% not compared fails it too, so the gate fails closed either way. Row C does not need it: the `factory-check.json` stamp it compares comes from the Python remainder that the scheduler's own shadow cycle spawns with `--shadow`.

## 2. The 2 h run

Let both pollers run for 2 hours without a restart. The scheduler writes one shadow record per 60 s cycle to `inbox/shadow-wakes.jsonl`. The verdict needs 120 joined cycles in the default 2 h window. A failed shadow run is left out of the count. So a restart or a missed cycle leaves fewer than 120 cycles, and the verdict fails. In that case, keep the daemon running and read the report again later.

## 3. Read the result

```bash
trusty-architect-sched parity --root <architect-dir> > <evidence-file>
echo "exit=$?"
```

Exit 0 is PASS and exit 1 is FAIL. The file is the owner's evidence. Add `--by-kind` to list the matched and one-sided rows per kind.

The verdict passes only when all of these hold:

- at least 120 joined cycles (`--min-cycles`);
- alerts and wakes at least 95% matched (`--min-match-pct`);
- no compared cycle differed in any per-step row, whatever its count;
- every B (state) and C (tap) row has at least 120 compared cycles (`--min-cycles`), 95% equal and at most 5% not compared;
- every A (alert) row with at least 120 compared cycles meets the same three rules.

An A row with fewer than 120 compared cycles is no alert evidence. If its step has a B row (only `morning_brief`, `dream` and `exited_step` do), the step is on state evidence only and its B row gates it. Otherwise the step has no gate evidence and is left out of the gate. A differed cycle in either kind of row still fails the verdict. The report prints such a row as `no alert evidence` with its counts.

The `step gate (#12301)` line names each failing row, then the steps on state evidence only and the steps with no gate evidence, `none` when a list is empty. The flip decision put to the owner quotes both lists. A run of 24 h or more that covers a morning brief shortens them (read it with `--since 1d`). A record with no ledger trace compares no step row, so the verdict fails. `cutover` without `--force` uses the same verdict.

## 4. The drill

Run the drill only when the owner asks for it. `cutover` stops the supervisor's tmux session, and `rollback` runs the Architect's `start-fleet-poll.sh`.

```bash
trusty-architect-sched cutover --force --root <architect-dir>
trusty-architect-sched status --root <architect-dir>
trusty-architect-sched rollback --root <architect-dir>
```

After `cutover --force`, `local/meta/cutover.json` says `live` and `inbox/cutover.log` has a line with `FORCED, parity not checked`. After `rollback`, the marker says `shadow`, the supervisor runs again, and the log has a `rollback:` line.

If the supervisor does not start, `rollback` exits non-zero. The marker already says `shadow`, so the scheduler does not wake either. Run `rollback` again once the cause is fixed.

Rollback leaves `inbox/poll-state.json` alone. The Python poller reads the `morning_brief`, `dream` and `exited` keys the Rust steps wrote, unchanged.

Tests: `crates/trusty-architect/tests/parity_gate.rs`, `crates/trusty-architect/tests/sched_cutover_drill.rs`.
