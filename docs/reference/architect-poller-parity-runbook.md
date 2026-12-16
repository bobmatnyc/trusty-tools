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

The Python shadow poller is required. Row C of the per-step section compares the Rust factory tap with Python's `factory-check.json` stamp in the shadow inbox. A cycle with no fresh stamp is not compared. More than 5% not compared fails the gate.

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
- every per-step row has at least 120 compared cycles and 95% equal;
- no per-step row has more than 5% of its cycles not compared;
- one exception to the two rules above: an A (alert) row with fewer than 120 compared cycles and more than 5% not compared. The report prints it as `insufficient alert evidence` with its compared count. It fails on any differed cycle, and passes only when the same step's B (state) row passes. Only `morning_brief`, `dream` and `exited_step` have a B row, so any other step in this state fails.

Alert parity for the quiet steps (such as `morning_brief`, `dream`, `share_request` and `stale_tasks`) is not shown by a 2 h run.

The `step gate (#12301)` line names each failing row. A record with no ledger trace compares no step row, so the verdict fails. `cutover` without `--force` uses the same verdict.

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
