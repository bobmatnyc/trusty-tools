# tcode durable session: design (draft)

Scope: make tcode (`trusty-code`, bin `tcode`; "tc" in the brief) keep its session across a restart, using
trusty-memory as the only durable store. Read-only pass over origin/main at
`.worktrees/tc-bedrock-temp` (`8f71e76414`). Line numbers are from that tree, so some differ by a few lines
from the brief's `d8d2b9bf4a` numbers. All paths are under `crates/`. Labels: **[V]** read in code today.
**[E]** my estimate. **[?]** not verified, with the check that settles it.

## Conclusion

1. Add one optional field, `managed_session_id` (UUID string), to `task.run` and `session.create`. It is additive
   and not breaking. `tcode run-task` (the client, not the daemon) reads `TM_MANAGED_SESSION_ID` and sends it.
   The daemon never reads the env var.
2. Persist session state as trusty-memory "fact_key" slot drawers (ADR-0028 Tier C: one slot, one live fact,
   a later write retires the earlier one). Slot writes are idempotent by construction. Turn text keeps using
   `chat_turn_append`.
3. Rebuild at adopt time, in a new module, fail closed when memory is unreachable.
4. Mid-run kill: recommend (a), mark the run interrupted and require a new `task.run` that carries a resume
   preamble. Do not replay.
5. An ephemeral `run-task` child is enough once state is persisted. A long-lived `serve` adds no durability.
6. Total [E]: 42-56 engineer-hours, 10-14 agent wall-clock hours, in four slices. S1 fits M1, S2a/S2b fit M2, S3 fits M3.

## 1. Protocol field

**Current behaviour [V].**
- `task.run` params (`task/protocol.rs:130-234`): `session_id: Option<String>` at `:173`. When it is set,
  `registry.status(id)?` runs at `:378` and an unknown id returns `session_not_found` (reuse arm, `:376-420`).
  When it is absent the mint arm calls `create_with_delegation` (`:432-450`).
- The id is minted at `session/registry.rs:373` (`Uuid::new_v4().to_string()`).
- `session.create` params (`session/protocol.rs:266-289`): `task, agent, project, workstream_id, delegate`.
- Neither params struct has `deny_unknown_fields`, so an old daemon silently ignores a new field.
- tm exports the id in the pane command (`trusty-mpm/src/runtime/tcode.rs:158-164`,
  `export TM_MANAGED_SESSION_ID='<id>'; tcode run-task ...`). It is a UUID
  (`trusty-memory/src/attribution.rs:115`). tc reads it nowhere (`grep` of `trusty-code/src` finds nothing).

**Change.**
- New field `managed_session_id: Option<String>` on both `TaskRunRequestParams` and `session.create`'s
  `CreateParams`. Name: not `session_id`, because `session_id` on `task.run` is a strict "must exist" contract that
  `task_run_unknown_session_id_errors` pins. Changing it would break ta, GUI and TUI expectations.
- Semantics of `managed_session_id` (mint-or-adopt):
  - Absent: today's behaviour, byte for byte.
  - Malformed (not a UUID after trim, lower-cased): `-32003 invalid_argument`. UUID-only also keeps the
    `session:<id>` memory tag free of injection.
  - Set together with `session_id`: `invalid_argument`.
  - Known in memory: adopt it as the reuse arm does. The existing project, workstream and `no_delegate`
    immutability guards (`task/protocol.rs:381-415`) apply unchanged.
  - Unknown in memory, durable record found in trusty-memory (S2): restore, then reuse.
  - Unknown in memory, no record: mint with that id. This needs a new `SessionRegistry::create_with_id`.
    Keep `create`/`create_with_delegation` signatures unchanged, because trusty-assistants, trusty-code-gui,
    trusty-code-tui and trusty-mpm link `trusty-code` as a library (`Cargo.toml` of each).
  - Memory unreachable while looking: fail closed (section 3).
- **Fallback to reading the env in the daemon: no.** `run_task.rs:77-84` already states the rule: env tiers are
  resolved in the client, because the daemon is a different process with a different environment. A shared
  `tcode serve` daemon (used by ta handoff) would otherwise adopt whichever pane's id it was first started
  from. The change is one line in `cli/run_task.rs::build_run_params` (`:242-264`) plus a UUID check.
- **Rolling-deploy guard.** A new client with an old daemon silently mints a different id. The client must
  compare the returned `session_id` with the one it sent and exit non-zero on a mismatch.

**Is it a breaking wire change?** No. It is additive and optional.
- ta handoff (`trusty-assistants/src/handoff/clients.rs:249-255`) builds `{task_description, project}` only. It
  sends no field and reads `session_id` back. Unchanged.
- GUI (`trusty-code-gui/src/bridge/mod.rs`) and TUI send no new field. Unchanged.
- tm: `build_spawn_command` already exports the env var, so identity needs no tm change. tm changes only for
  S3 (relaunch with the same id and a resume task).

**Crates that change together.** S1: `trusty-code` only (protocol, registry, `cli/run_task.rs`). Direct
dependents get rung-4 tests: `trusty-assistants`, `trusty-code-gui`, `trusty-code-tui`, `trusty-mpm`. S2:
`trusty-code` only. trusty-memory needs no change [V: `memory_list` returns `content`, `tags`, `fact_key`,
`expires_at` per drawer, `trusty-memory/src/tools/memory_ops.rs:382-403`; `chat_*` is reachable through the
`tools/call` envelope, `memory_envelope.rs`]. S3: `trusty-code` plus `trusty-mpm` (relaunch).

**Coupling to fix in S2.** `workstreams/store.rs:118-126` prunes session ids that are not in the in-memory
registry at boot (#4579). With durable sessions that deletes the workstream link of every restorable session.
Reconcile must run after restore, or prune only ids that have no durable record.

## 2. What to persist, when, how

**One hook.** Every state change already funnels through `SessionRegistry::record` (`session/registry.rs:1018`)
or a named `set_*` method. Add one post-lock call in each place to a new `session::durable::Persister`
(new files, because `registry.rs` is 1135 lines and `executor.rs` 1089, both over the 500 cap, so no net
growth there). The Persister coalesces per slot (debounce about 1.5 s) and flushes on run end, because each
slot write creates a drawer, retires the previous one, and embeds the text.

**Storage API.** `memory_remember` via the existing `call_tool_wrapped` (`memory_envelope.rs:91`), with
`force: true`, `type: "Status"`, `fact_key`, `expires_at`, and tags `tcsess:<id>` plus `tcstate:<aspect>`.
Do not use `memory_note`: it pins importance 1.0. Use a tag that `recall_session`
(`tools/recall_session.rs`, filters on `session:<id>`) does not match, so state does not pollute model recall.
Slot key shape: `tc-session:<uuid>/<aspect>`. The key is namespaced as the ADR-0028 rule requires; a bad key
is silently stored as an ordinary drawer, so a startup self-check must assert the response says `tier: "C"`.
`expires_at`: rolling 30 days, refreshed by each write (product choice 2 below). Reading back is
`memory_list(tag=tcsess:<id>, limit=200)` and keeping rows whose `fact_key` is non-null (a displaced row
reads null, `memory_ops.rs:396`).

| State | Hook point | Record (JSON in the drawer text) | Idempotency | Size [E] |
|---|---|---|---|---|
| Session record | `create_with_id`/`create_with_delegation` (`registry.rs:366`), `bind_workstream`, `transition` (`:1040`) | slot `/record`: `{id, task, agent, project_root, workstream_id, no_delegate, created_at, mode, status, runs_completed}` | slot replace; the id is the key | 0.5 KB |
| Job start/end | executor start (`task/executor.rs:445-493`, where the sink is fetched) and just before `SessionDone` | slot `/job`: `{run_id, state: running\|finished\|failed\|cancelled, task, started_at, ended_at, max_turns}` | slot replace; `run_id` (new uuid per `task.run`) is the reconcile key. The end write is awaited, not queued | 0.3 KB |
| Goals | `registry_goals.rs:60,78` and the model tools `tools/goals` | slot `/goals`: the 5 `GoalSlotRecord`s (`transcript.rs:92`) | slot replace | up to 2 KB |
| Todos | `registry_todos.rs:53` (`set_agent_todos`) | slot `/todos`: `[{agent_id, name, items[]}]`, roster order, rows with a checklist only | slot replace | 1-3 KB |
| Approvals | `registry_permission_events.rs:27,55` | slot `/approvals`: pending list `{request_id, tool, subject, rule, at}` plus resolved decisions as an audit tail (last 20). Pending entries are not authority | slot replace | 1-2 KB |
| Result | `registry_task_result.rs:34` | no slot of its own: the `TaskResult` (`task_result.rs:151`) is part of the `Session` in `/record` (S2a shipped `/record` and `/job` only) | with the record | 0.5 KB |
| Context budget | `record_context_budget` | slot `/budget`: the last snapshot with its low-water mark and sample count (display only; recomputed next turn, `events.rs:764`) | slot replace | 0.3 KB |
| Turn text | existing `memory_sink.enqueue` (`task/executor.rs:665-667`) | `chat_turn_append {session_id=<tc id>, prompt, response}` plus the existing `memory_remember` drawer (`memory_sink.rs:571-585`). Add a `run:<n>` tag | append, at-most-once today (no retry; failures drop, `:605-613`). Gaps detected by `runs_completed` vs chat count | 1-20 KB per run |
| Transcript tool calls | not persisted | none | n/a | MBs; would be a new store |

**Not persisted by design.** Event ring (`registry.rs:71`), search audit (`:165`), live attachments. They are
observability, not session state.

**Remembered approvals (`allow_for_session`, `permissions/session.rs:130-165`) are not restored.** They are
authority; restoring them across a process death widens trust silently. A restarted session re-asks.

**Can final-reply text rebuild a usable transcript?** Yes for conversation continuity, no for working
memory. The recorded `response` is `pm_transcript.assistant_text_since(turn_mark)` (`executor.rs:650`): all
assistant text of the run, aggregated, with no tool calls or tool results. One record is written per
`task.run`, not per LLM turn (the code comment at `executor.rs:644-648` calls this the accepted fallback).
A rebuild from `(task, reply)` pairs gives a valid alternating user/assistant history with no dangling
`tool_use`, which provider APIs accept. The model loses file contents it had read and the exact edits it made
(it keeps only its own prose about them), and it can re-read files and see the work in `git diff`. I
recommend a text-only rebuild plus a resume preamble (section 4). Recording tool calls means storing file
reads and command output, which is an unbounded second store the constraint forbids. If an edit ledger is
wanted, record only mutating tool calls as `{tool, subject, outcome}` (about 150 bytes each), which S3 does.

## 3. Rebuild at session start

**Where.** New `session/durable_restore.rs`, called from the adopt arm of `task_run_with_permissions`
(`task/protocol.rs:376`) and `session.create`, before the existing guards and before `begin_pm_transcript`
(`executor.rs:469`). `Transcript` gets a `restore(system, pairs, goals)` constructor (its fields are private,
`agent_loop/transcript.rs:119`); the system prompt is rebuilt by the existing assembly, not stored.

**Reads, in order.**
1. Resolve the palace from the request's project (`derive_palace_id_for_project`, `memory_sink.rs:662`) and
   the socket (`resolve_recorder_socket`, `:683`).
2. `memory_list(tag=tcsess:<id>)`: `/record` first. Check its project root against the request binding
   with the existing mismatch guard.
3. `chat_session_get(session_id=<id>)`: turns, in order.
4. Apply `/goals` into the transcript's goal slots, `/todos` into the agent roster rows
   (`running: false`, `registry_todos.rs:53`), `/budget`, `/approvals` (pending entries become
   `expired` audit rows), then `/job`.
5. Insert into the registry map with `seq = 0` and an empty ring. Emit one `Event::Log` "session restored from
   memory, N turns, M slots" so a client sees it.

**Result is a tri-state: Found, NotFound, Unavailable.**
- NotFound means memory answered and holds no `/record`. Mint with the given id.
- Unavailable means transport failure, or any error that is not a clean empty list. **Fail closed:** return a
  retryable error (`session_restore_unavailable`) and register nothing. Reason: minting an empty session under
  the real id would let its first slot write replace the real durable record (a retire-on-write slot), which
  is data loss. A restore that failed must never advance state as if it succeeded.
- Partial reads (record found, turns missing or gap detected via `runs_completed`): restore with
  `restored: "partial"` in `session.status`/`get_transcript` (reuse `MemoryDurabilityStatus`,
  `transcript.rs:65`, #2425), and tell the model in the preamble that earlier history is incomplete.
- Ephemeral project root (`PalaceCreation::Forbidden`, `memory_sink.rs` module docs #4638): there is no
  durability. Mint, and report `durable: false`. Never create a palace to restore.
- **[?]** A missing palace: whether `memory_list` on a nonexistent palace errors or returns an index (the
  tool description says an index appears only when no palace is named). Check against a sandbox
  trusty-memory before coding; if it errors, map "palace not found" to NotFound via `palace_list`.

**Product choice 1 (memory down on adopt).**
- (A, recommended) Fail closed with a retryable error. tm retries or surfaces it. No silent loss.
- (B) Start degraded: mint a new session under a fresh tc id, durable writes suspended, flagged
  `restored: false`. The pane keeps working; its history is gone and tm's id no longer equals tc's id.
- (C) Start under the managed id with writes suspended until memory returns and a re-check says NotFound.
  More state to get wrong.

## 4. Mid-run resume

Facts [V]: a run killed mid-turn writes no turn record (the enqueue is after the loop, `executor.rs:665`);
`pm_transcript` is stored back only when the loop returns (`:656`); a pending approval is a oneshot sender
in process memory, and a dropped sender or timeout denies, never allows (`permissions/gate.rs:614-624`,
300 s default `:43`).

**Options.**
- (a) Mark interrupted, require a new `task.run`. No replay. Recommended.
- (b) Resume from the last completed LLM turn. Needs a per-turn checkpoint of the full transcript including
  tool results (large) and a way to re-seed the loop mid-turn. Large change, and it still must decide
  whether the in-flight tool call ran.
- (c) Replay the run. Re-executes writes, shell commands and PR calls. Unsafe.

**Recommended design (a).**
- At restore, `/job.state == running` with no live process becomes `interrupted`. Wire status stays `failed`
  with a persisted `interrupted: true` and `interrupted_run_id`. Adding a `SessionStatus` variant
  (`session/model.rs:44-53`) would change what ta, GUI and TUI deserialize, so avoid it.
- The task text and run id are in `/job`, so tm can show "interrupted: <task>" and relaunch.
- The next `task.run` on that id gets a system-side preamble: the interrupted task, the mutating tool journal
  (below), and an instruction to verify the working tree (`git status`, `git diff`) before repeating any
  step.
- Mutating tool journal (S3 only): at `Event::ToolStarted` for write-class tools (fs write/edit, bash,
  `git`, PR tools) enqueue `{run_id, tool, subject}` to slot `/job` journal tail (last 50). This is
  best-effort. The queue is fire-and-forget, so the call in flight at the kill can be missing. The preamble
  therefore says "the last action may be unrecorded". Tool calls are not idempotent and we do not pretend
  they are.
- Pending approvals at death: **expire, do not re-ask.** The tool call they guarded died with the process;
  re-asking would prompt for an action nothing is waiting on. Restored state shows them as `expired`. If the
  model still wants the action, the new run asks again through the normal gate. Re-grant of
  `allow_for_session` is not restored (section 2).

**Product choice 2 (retention TTL of state slots).** (A, recommended) 30 days rolling, refreshed per write.
(B) 7 days. (C) 24 h default of Tier C (too short for a pause over a weekend). A session idle past the TTL
restores as NotFound and mints new.

**Product choice 3 (what the new run sees after an interrupt).** (A, recommended) preamble plus text-only
history. (B) preamble only, no prior replies (cheapest context, loses conversation). (C) ask the operator
before every restored run to confirm. Multiple prompts for tm panes with nobody watching; not recommended.

## 5. Ephemeral child vs long-lived `serve`

`run_task::run` spawns an ephemeral `serve --stdio` child per invocation (`cli/run_task.rs:92`) and reads
the run record before shutdown because "the ephemeral child takes its in-memory session with it on exit"
(`:147-151`). Persist plus rebuild makes this sufficient:
- Durability then comes from trusty-memory, not from the process. A long-lived `serve` still dies on a crash
  or reboot, which is the case being fixed, and it would hold a single shared env for every pane.
- Cost of rebuild per `run-task` start: one `memory_list` plus one `chat_session_get` over the UDS
  (single-digit to tens of ms [E]), only when `managed_session_id` is set.
- ta handoff, GUI and TUI already use the long-lived `tcode serve` socket (`clients.rs:222-262`). They also
  benefit from S2 on a serve restart, after S2 adds the same durable lookup to the existing strict
  `session_id` arm (a no-wire-change follow-up, listed under S2b).
- One real issue for the ephemeral child: it exits right after `SessionDone`, and the sink drain is queued
  (`memory_sink.rs:357-402`). The job-end and result writes must be awaited before `SessionDone`, or a
  finished run restores as `running`, which the `run_id` and turn-count check then misclassifies as
  interrupted.

## 6. Size and slices

Estimates [E], not measured. Engineer-hours include tests and review rounds. Agent wall-clock assumes one
engineer agent plus a code-critic round on rung 5.

| Slice | Content | Rung | Eng-hours | Agent wall-clock |
|---|---|---|---|---|
| S1 | `managed_session_id` on `task.run` and `session.create`, `create_with_id`, client reads env and checks the echo | 4 | 6-8 | 1.5-2 h |
| S2a | Persister, slots `/record` `/job` (the task result rides in `/record`), text-turn rebuild, tri-state restore, fail closed, workstream prune fix | 5 | 14-18 | 3-4 h |
| S2b | Slots `/goals` `/todos` `/approvals` (expired) `/budget`; durable lookup in the strict `session_id` arm | 5 | 10-14 | 2-3 h |
| S3 | Interrupted marking, mutating-tool journal, resume preamble, tm relaunch with the same id | 5 | 12-16 (tm side unsized beyond this; I did not read tm's Intent Ledger) | 3-4 h |
| Total | | | 42-56 | 10-14 h |

Each slice's failing-first restart test (daemon from `scripts/sandbox_code_daemon.sh`, trusty-memory from a
sandbox socket, `TCODE_MOCK_LLM`):
- **S1.** `TM_MANAGED_SESSION_ID=<uuid> tcode run-task ...` then `session.status` returns that id. Fails today:
  id is random (`registry.rs:373`). Also: malformed id gives `invalid_argument`; old-daemon echo mismatch exits
  non-zero.
- **S2a.** Run one task to completion with id X, `kill -9` the daemon, start a new daemon, `task.run
  managed_session_id=X`: `session.status` shows the same task/project/status, and the mock LLM's request body
  contains the prior reply. Fails today: unknown session. Negative: same flow with the memory socket pointed
  nowhere returns `session_restore_unavailable` and `session.list` stays empty.
- **S2b.** Set goals and a todo list, kill, restart, adopt: `session.get_goals` and `session.get_agents` return
  them. Fails today: `get_goals` returns `[]`. Also: a pending approval before kill shows `expired` after,
  and a remembered grant is absent (the tool call asks again).
- **S3.** Mock LLM script issues a write tool then blocks; `kill -9`; restart; adopt: `session.status` reads
  `failed` with `interrupted: true`; the next run's first request contains the journal entry and the verify
  instruction; the write tool is not re-executed (mock tool counter stays at 1). Fails today: no record.

## 7. Milestone recommendation

- **M1 12-08: S1.** It is additive, one crate, and the identity item the matrix already names. It also unblocks
  S2 tests. Risk: low. No persistence, so no restart story yet; M1 should not claim one.
- **M2 12-18: S2a, then S2b if S2a lands by about 12-13.** M2's themes are continuity, memory, identity; S2 is that
  work. S2a alone delivers "restart keeps the session and the conversation". S2b (goals/todos/approvals) is the
  stretch; if it slips, S2a still ships and the restart story says goals and todos are not preserved.
- **M3 01-15 (tcode 0.9.0 if changed): S3 and the tm relaunch.** It needs a tm change and has the safety
  review (journal, preamble). Interrupted-run handling is not needed for the conversation to survive.
  A restart during a run just loses that run's reply until S3.

## Open checks before S2 starts
1. Missing-palace response of `memory_list` and `chat_session_get` (section 3 [?]).
2. Confirm the `tier: "C"` admission on a slot write against a live sandbox daemon, and that a displaced
   row still lists with `fact_key: null`.
3. Drawer churn from slot writes in a shared project palace (each write embeds a drawer): measure with the
   debounce on; if noisy, keep slots in a dedicated room via `room: "tc-sessions"`.
4. Whether `SessionStatus`-bearing clients (GUI/TUI) tolerate a `failed` session that carries `interrupted`.
