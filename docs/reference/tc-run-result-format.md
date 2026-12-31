# trusty-cloud run result file, `schema_version` 1

trusty-cloud is the cloud harness that runs `tcode` (trusty-code) coding tasks on
Bedrock models, mainly Ergo. Its goal is coding tasks at 30% of the cost of
Claude. Each run writes one result file. That file is the only source for the
Cloud Sessions page.

Issue: [#14139](https://github.com/bobmatnyc/trusty-tools/issues/14139). The
driver that writes the file: [#14140](https://github.com/bobmatnyc/trusty-tools/issues/14140).

The Rust type is `trusty_code::run_result::RunResult`
(`crates/trusty-code/src/run_result/mod.rs`). The test
`run_result::tests::the_reference_example_parses` parses the example at the end
of this page into that type. A renamed, added or dropped key fails it.

## File and writers

- One file per run: `<run-dir>/metrics.json`. The run directory is outside the VM.
- The driver is the only writer. It replaces the file atomically: it writes a
  temp file, then renames it.
- `tcode` supplies the model and turn figures through its transcript
  (`session.get_transcript`) and its events (`LlmRequested`, `LlmResponded`).
  The driver copies them in with the signer figures, and adds timing, test,
  compute, budget and teardown.
- Writes: at run start; after each step and task, and at least every 5 min; a
  final write before teardown; one more after the teardown check. That last
  write changes only `teardown`, `run.node.status`, `cost` and `updated_at`.
- When the driver was killed, the file keeps its last write, which can say `done`
  and show partial totals. The next `tc-run` verb on the run corrects it. So a
  reader trusts the figures only when `records.state` in the run's `run.json` is
  `complete`; `tc-run status <run-id>` checks it (#14192).

## The unknown rule

- A value that is not measured, or has not happened yet, is the JSON string
  `"unknown"`. Never `0`, `null`, `""`, `[]` or a missing key. This applies to
  every field that the table marks "or unknown".
- A consumer tests the type: a number is a measurement (`0` is a real zero);
  the string `"unknown"` is not. Do not coerce it to a number.
- A total is `"unknown"` if any part of it is unknown.
- A model call that reports 0 input and 0 output tokens is unknown, including
  its cache counts and cost: the shared response type stores a missing count
  as 0. A cache count of 0 on a counted call is unknown too, because a provider
  that omits it looks the same. A cache total with such a call in it is unknown
  (#14139).
- Cost can be known while the cache counts are unknown: a cost comes from the
  provider or the price table, and a cache count of 0 does not make it unknown.
- A call on a model with no row in `perf/pricing.rs`, and no cost from the
  provider, has an unknown cost. `pricing_for`'s fallback rate is never a
  measurement.
- `tcode` applies the same rule in every mode. A transcript total with an
  unknown turn is unknown (`tokens_unknown: true`, `cost_usd: null`), in normal
  mode as well as micro mode. A call cut off by the deadline, the PM's or a
  delegated coder's, has unknown usage, so the run's totals are unknown too. So
  does a failed call that may have been charged (`uncertain_calls`), retried or
  not. Such a call has no turn, so the driver reads the flags: a transcript with
  `tokens_unknown` or `uncertain_calls` gives `usage` token counts and model
  USD of `"unknown"` (#14139). A saved transcript that covers fewer tasks than
  the run (`tc_tasks_covered`) lacks the later tasks' turns, so it gives the
  same, and `usage.pm.turns` and `usage.coder.turns` are `"unknown"` too.

## Run mode

`run.mode` is one of:

| Value | Meaning | Built |
|---|---|---|
| `directed` | One driver runs one task list on one node. | yes, the only mode built |
| `factory` | Reserved for a later design. No producer writes it. | no |
| `hive` | Reserved for trusty-hive: delegation and control across sessions. No producer writes it. | no |

A reader that meets `factory` or `hive` today has a file from a later producer.

## Work status and node status

The state of the work and the state of the machine are two fields, because
they change at different times.

- `run.work_status`: `queued`, `running`, `done`, `failed`, `cancelled`.
  `done` means the work finished; the test outcome is in `test`.
- `run.node.status`: `provisioning`, `active`, `decommissioning`,
  `decommissioned`, `failed`, or `"unknown"`.

A cloud session stays `active` until its work stops (`done`, `failed` or
`cancelled`). Then the node goes to `decommissioning` and `decommissioned`. A
`work_status` of `done` with a node still `active` is a run whose teardown has
not run yet.

## Acceptance

`run.accepted` is `true`, `false` or `"unknown"`: whether a reviewer or the
owner accepted the run's result. It is `"unknown"` until one of them decides.
A passing test does not set it.

## Fields

Sources: T = `tcode` transcript, E = `tcode` events, S = signer log, D = driver.
"Or unknown" means the field may hold `"unknown"`; every other field always
holds a value.

| Field | Type / unit | Source | Or unknown |
|---|---|---|---|
| `schema_version` | int, `1` | D | no |
| `updated_at` | ISO-8601 UTC | D | no |
| `run.run_id`, `run.repo`, `run.sha` (pinned), `run.task` | string | D | no |
| `run.session_id` (one per run; follow-ups reuse it) | string | T | yes |
| `run.mode` | `directed`, `factory`, `hive` | D | no |
| `run.work_status` | see above | D | no |
| `run.accepted` | bool | D, from the reviewer or owner | yes |
| `run.node.provider`, `.instance_type`, `.region` | free string; no account, profile or role name | D | no |
| `run.node.status` | see above | D | yes |
| `times.started` | ISO-8601 UTC | D | no |
| `times.checkout_done`, `times.ended` | ISO-8601 UTC | D | yes |
| `times.first_response` | ISO-8601 UTC; S logs it at call end, so an upper bound | S | yes |
| `times.duration_ms` | ms | D | yes |
| `times.tasks[]` | list of `started`, `ended`, `duration_ms`, `status` (work status) | D | the list, and each entry's `ended` and `duration_ms` |
| `models.pm`, `models.coder` | model id | T `TurnRecord.model` | yes |
| `usage.pm`, `usage.coder`: `turns` | count | T, grouped by `role` (`pm`; every other role is coder) | yes |
| `.input_tokens`, `.output_tokens` | tokens | T `prompt_tokens`, `completion_tokens` | yes |
| `.cache_read_tokens`, `.cache_write_tokens` | tokens | T `cache_read_tokens`, `cache_creation_tokens` | yes |
| `calls[]` | list, one entry per model call | E, matched with S | the list |
| `calls[].role` | `pm`, `coder` | E `role` | yes; `"unknown"` on a call only the signer saw |
| `calls[].model` | model id | E `model` | yes |
| `calls[].signer_model` | model id | S, the model on the signer's entry | yes |
| `calls[].input_tokens`, `.output_tokens` | tokens | E `prompt_tokens`, `completion_tokens`; S | yes |
| `calls[].cache_read_tokens`, `.cache_write_tokens` | tokens | E `cache_read_tokens`, `cache_write_tokens`; S | yes |
| `calls[].latency_ms` | ms | E `latency_ms` | yes |
| `calls[].result` | `ok`, `failed` | E `result`; S `status` | yes |
| `cost.pm_usd`, `cost.coder_usd` | USD | S matched with E by token counts; with no signer log, D from T tokens and the price table (`perf/pricing.rs`) | yes |
| `cost.model_usd` | USD | S, sum of `cost_usd` | yes |
| `cost.compute_usd` | USD | D, instance seconds times price | yes |
| `cost.known_usd` | USD, a lower bound | D, see the cost rules | only before the VM runs |
| `cost.total_usd` = `model_usd` + `compute_usd` | USD | D | yes |
| `cost.budget_usd`, `cost.budget_left_usd` = budget − total | USD | D | yes |
| `cost.cost_basis` (of `model_usd`) | `signer`, `price-table` | D | no |
| `cost.is_worst_case` | bool; S `cost_is_worst_case`, true if any call | S | yes |
| `cost.is_final` (false while compute is an estimate or a call may be open at the signer) | bool | D | no |
| `test.command`, `test.exit_code` (last run) | string, int | D runs the test itself | yes |
| `teardown.result` | `clean`, `leftovers`, `failed` | D | yes |
| `teardown.leftover` | list of strings; `[]` only after a check found nothing | D | yes |
| `reconciliation.signer_tokens`, `.transcript_tokens` (all four kinds summed) | tokens | S, T | yes |
| `reconciliation.signer_usd`, `.transcript_usd` | USD | S; T priced | yes |
| `reconciliation.mismatch` (tokens differ, or USD differs by more than 0.01) | bool | D | yes |

## Cost rules

- `compute_usd` is one figure for the VM and is counted once.
- `total_usd` = `model_usd` + `compute_usd`, and is `"unknown"` while either
  part is.
- `known_usd` is the sum of the cost parts measured so far: `compute_usd` when
  known, plus `model_usd` when known, or else what the signer has logged so far
  without worst cases (with no signer log: the known ones of `pm_usd` and
  `coder_usd`). It is a lower bound. It is never `"unknown"` once the VM runs.
  The page shows it as "at least $X" while `total_usd` is `"unknown"`.
- `pm_usd` + `coder_usd` is a split by role and need not equal `model_usd`:
  the signer also sees failed calls and retries.
- The signer log has no role. `pm_usd` and `coder_usd` are given when every call
  that cost something matches a `tcode` event by its token counts, and are
  `"unknown"` otherwise, never `0` (#14193).
- With a signer, `model_usd` and the cost per role are `"unknown"` and `is_final`
  is false until the signer has stopped with no call in flight and a spend equal
  to the sum of its calls. A retried call can be open without a `tcode` event.
- When `is_worst_case` is true, `model_usd` and `total_usd` are upper bounds and
  `budget_left_usd` is a lower bound.
- With no signer log, `cost_basis` is `price-table` and `model_usd` =
  `pm_usd` + `coder_usd`.

`Cost::derived_total` and `Cost::derived_known` in the Rust type compute the
two derived figures; the example's figures follow them.

## Model-call events from `tcode`

`tcode` emits `LlmRequested` before every model call and `LlmResponded` after
it, on the session's event stream, for the PM and every delegated agent, and
for each retry attempt. A failed or cancelled call still gets its
`LlmResponded`, with `result: "failed"`. Emission never blocks or fails the
call; a dropped event is logged.

| Field | `LlmRequested` | `LlmResponded` |
|---|---|---|
| `session_id`, `agent_name`, `agent_id` | yes | yes |
| `role` (`pm` for the session's top agent, else `coder`) | yes | yes |
| `call_id` (pairs the two events) | yes | yes |
| `model` | the requested slug | the model the provider reported, else the requested slug |
| `prompt_tokens` | `"unknown"` (not known before the call) | tokens or `"unknown"` |
| `completion_tokens`, `cache_read_tokens`, `cache_write_tokens` | — | tokens or `"unknown"` |
| `latency_ms` | — | ms, from request to the end of the response |
| `result` | — | `ok`, `failed` |

## Signer entries and the final write

1. **Role on signer entries.** The signer log has no role or latency. `tcode`
   emits the events above, with cache fields and a failure result, and the
   driver matches them to signer entries. A call only the signer saw keeps
   `role: "unknown"`. Each signer entry carries the model it signed (the signer
   signs one model only); the driver records it as `calls[].signer_model`, the
   per-call proof of the effective model.
2. **The write after teardown when the driver dies.** The VM is still
   terminated, but the file stays at `running` and `teardown` stays
   `"unknown"`. The driver's finalize step (`tc-run finalize <run-id>`) runs the
   teardown check and the last write. It is idempotent: running it twice gives
   the same file. A second run on a finalized file (`cost.is_final` true,
   `teardown.result` not `"unknown"`) writes nothing, so `updated_at` does not
   move.

## Example (mid-run, complete)

```json
{
  "schema_version": 1,
  "updated_at": "2026-12-23T21:14:00Z",
  "run": {
    "run_id": "r-001", "session_id": "s-abc", "repo": "example/repo", "sha": "0123abc",
    "task": "Add a --json flag", "mode": "directed", "work_status": "running",
    "accepted": "unknown",
    "node": {"provider": "aws", "instance_type": "m7i.large", "region": "us-east-1",
             "status": "active"}
  },
  "times": {
    "started": "2026-12-23T21:05:00Z", "checkout_done": "2026-12-23T21:09:10Z",
    "first_response": "2026-12-23T21:09:40Z", "ended": "unknown", "duration_ms": "unknown",
    "tasks": [{"started": "2026-12-23T21:09:10Z", "ended": "unknown",
               "duration_ms": "unknown", "status": "running"}]
  },
  "models": {"pm": "amazon.ergo-1.0", "coder": "unknown"},
  "usage": {
    "pm": {"turns": 2, "input_tokens": 8100, "output_tokens": 640,
           "cache_read_tokens": "unknown", "cache_write_tokens": "unknown"},
    "coder": {"turns": "unknown", "input_tokens": "unknown", "output_tokens": "unknown",
              "cache_read_tokens": "unknown", "cache_write_tokens": "unknown"}
  },
  "calls": [
    {"role": "pm", "model": "amazon.ergo-1.0", "signer_model": "amazon.ergo-1.0",
     "input_tokens": 4000, "output_tokens": 300, "cache_read_tokens": "unknown",
     "cache_write_tokens": "unknown", "latency_ms": 2100, "result": "ok"},
    {"role": "pm", "model": "amazon.ergo-1.0", "signer_model": "amazon.ergo-1.0",
     "input_tokens": 4100, "output_tokens": 340, "cache_read_tokens": "unknown",
     "cache_write_tokens": "unknown", "latency_ms": 2400, "result": "ok"},
    {"role": "unknown", "model": "unknown", "signer_model": "amazon.ergo-1.0",
     "input_tokens": "unknown", "output_tokens": "unknown", "cache_read_tokens": "unknown",
     "cache_write_tokens": "unknown", "latency_ms": "unknown", "result": "failed"}
  ],
  "cost": {
    "pm_usd": 0.011, "coder_usd": "unknown", "model_usd": "unknown", "compute_usd": 0.017,
    "known_usd": 0.028, "total_usd": "unknown", "budget_usd": 4.00,
    "budget_left_usd": "unknown", "cost_basis": "signer", "is_worst_case": "unknown",
    "is_final": false
  },
  "test": {"command": "unknown", "exit_code": "unknown"},
  "teardown": {"result": "unknown", "leftover": "unknown"},
  "reconciliation": {"signer_tokens": "unknown", "transcript_tokens": "unknown",
                     "signer_usd": "unknown", "transcript_usd": 0.011,
                     "mismatch": "unknown"}
}
```
