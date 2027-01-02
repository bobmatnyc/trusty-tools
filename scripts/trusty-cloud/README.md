# tc-run: the trusty-cloud POC driver

Issue: [#14140](https://github.com/bobmatnyc/trusty-tools/issues/14140).
Result file: [tc-run-result-format.md](../../docs/reference/tc-run-result-format.md).

`tc-run` runs on the Mac and drives one trusty-cloud session on a node.
Python 3.11+, stdlib only. The container image lives in `container/` and is
not part of the driver.

## Verbs

```
tc-run start --node evo --repo <path|url> --sha <sha> (--task "<text>" | --task-file <path>) --test "<cmd>"
             --image <ref> --test-image <ref> [--model mock|live|fake-upstream] [--model-id us.amazon.ergo-1.0]
             [--mock-mode echo] [--signer-url <url>] [--cpus N] [--memory SIZE]
             [--deadline-min 30 (at most 30)] [--budget-usd 3] [--pm-max-turns 1000]
             [--follow-up-wait-s 60 (0 to 600)] [--template <folder> (see 'Session templates')]
             live on the node also: --fwd-image <ref> --signer-log <path> [--signer-port <port>] [--fwd-idle-s 300]
tc-run watch <run-id> [--after-seq N] [--follow] [--json]
tc-run send <run-id> ("<text>" | --text-file <path>)       # session.send; prints queued:true|false
             [--after-event KIND[:TOOL] [--wait-s 300]]  # first wait for that event, e.g. tool_started:bash
tc-run cancel <run-id>               # session.cancel only; prints status:cancelled; a follow-up may follow
tc-run stop <run-id>                 # ends the run and waits for its agent; prints stopped:<by> patch_saved:true|false cleanup:<result>
tc-run follow-up <run-id> ("<text>" | --text-file <path>)  # task.run with the same session_id
tc-run finalize <run-id>             # patch.diff, separate test step, metrics.json; idempotent
tc-run status <run-id>               # run.work_status, node.status, cost.known_usd, stop.by/reason
tc-run teardown <run-id>             # remove the containers, check the run label is gone
tc-run cleanup (<run-id> | --all)    # remove whatever carries the run label (any run's with --all); prints
                                     # removed:, left:, cleanup:clean|leftovers|unproven; records it in the run.
                                     # clean: no container, volume or `tc-runs/` folder of the run is left
```

Concurrent runs (#14140): start one signer per run, each with `--port 0` and its own `--log`. `start` takes
the signer's port from the log's last `start` line (`--signer-port`, if given, must match it) and refuses a
signer log or port that another live run uses, so each run has its own tunnel target and spend ledger. Each
run has its own id, run dir, `ctl.sock`, node directory `$HOME/tc-runs/<run-id>/` and run label; every stop
path and `cleanup <run-id>` touch only that label. `cleanup --all` touches every run: never use it while
other runs are live.

`--model fake-upstream` (#14140) is a rehearsal: the signer runs with `--upstream` to `signer/fake_bedrock.py`,
and the link opens as for `live`. `start` reads the signer's last `start` line in `--signer-log` and refuses a
fake upstream for `live`, the real Bedrock for `fake-upstream`, and a signer that has not started. Such a run is
never acceptance: `metrics.json` `run.accepted` is `false`, and `run.json`/`measurements.json` say
`upstream: fake`.

A run ends by itself when its work is done (#14187, `tc_run/completion.py`). After the last task has ended (done, failed
or cancelled) it waits `--follow-up-wait-s` (default 60 s, at most 600 s, `0` for none). Each `send`, `follow-up`,
`cancel` or `finalize` in that time is served and starts the wait again; the run deadline bounds all of it. Then the driver
cuts the model link, saves the patch, runs the test step, writes `metrics.json`, and removes everything, in that order.
From the start of that end every further request is refused with "the run is complete and is ending by itself", or, until
the patch is saved, with the `NOT SAVED` text below, so none is accepted and lost; a request that came first is served, and the run goes on.

- `status` prints `stop.by=completion` and `cleanup=clean`, and `metrics.json` has `teardown.result: clean`. No `finalize`
  or `teardown` is needed; both still work and write nothing.
- A removal that is not proven gives `cleanup=unproven` (`leftovers` when the listing still names something) and
  `node.status=failed`; `tc-run cleanup <run-id>` settles it. While the agent has not ended yet, `status` prints
  `cleanup=ending (...)`, never `clean`.
- A patch that cannot be saved (e.g. git fails on the node, or the disk here is full) keeps the run up, as its container
  has the only copy. The model link stays cut, and every request is refused. `status` prints `patch=NOT SAVED (why)` with
  what to do, and `cleanup=not started`; it does so also while the first try is still running. The agent tries again 15 s
  after a try that failed; once the patch is saved the run ends as usual.
  At the deadline it tries once more and then removes the container: a patch that still cannot be saved is lost, but for
  the last copy (see "Copies of the change"), `stop.by` is `deadline`, and `stop.error=` says so. `stop`, `teardown` and
  `cleanup` also try once more and remove.
- How long saving the patch may take (#14472, `stops.save_limit_s`). The automatic end: until the deadline's stop, which
  comes min(60 s, deadline/10) before the deadline. Any stop cuts that try at once, and its own last try starts from
  nothing: at most 60 s, and never into the last sixth of that lead, which is for the removal:
  10 s when the deadline is 10 min or more. On the real node the removal took 1.6 and 2.5 s (two stops), and a whole stop,
  with its save, 1.7 to 5.1 s (13 stops), so 10 s is about twice the longest. This holds for every stop, whatever its cause
  and also during a task (#14479): at the deadline a save has about 50 s. When that is not enough, the work is failed, and
  the last copy is what is left.
- Two limits of the deadline, both accepted (#14479):
  - Under about 5 min, the removal can end after the deadline. Saving the patch goes first, and a shorter deadline keeps less
    time for the removal: 5 s of 5 min, 2 s of 2 min, 1 s of 1 min. All containers go in the first command after a slow or
    hung last try, so they are late when that one command takes longer than the time kept.
  - With a slow node, or one that no longer answers, the driver's removal can be late or never come, at any deadline. The
    coding container, the forwarder sidecar and the test container then end by themselves: their own `timeout` sends SIGTERM at
    the deadline and SIGKILL 10 s later, and `--rm` removes them. Both times count from the container's start, so its start-up
    delay comes on top: they can outlive the deadline by about 10 s plus that delay.
- The test container's limit is the run's deadline for every test step, also for a `finalize` after the run has ended (#14479). So
  it holds when nothing else removes the container: the driver gave up on a test after 30 min, was interrupted or killed, or its
  agent was killed. The end of the agent does not end it (#14692). Until then the container can still run although `cleanup` in `run.json` says `clean` from the run's own end;
  `tc-run teardown` or `tc-run cleanup` removes it at once. With less than 2 s left, or after the deadline, no test starts:
  `finalize` says so, exits 1 and leaves `test.log` and `test_run` as they were. See 'Test a saved patch by hand'.
- A test that this limit ended has no exit code, whatever it printed: `test_run.error` in `run.json`, `test.log` and the
  text of `finalize` say why.
- `cleanup.at` in `run.json` is the time of the last proof (more commands, made twice when the stop cut one), so it can be later
  than the deadline when the containers were gone in time.
- Another step that fails (no test result, a full disk) is in `run.json` `stop.errors` and printed as `stop.error=`; the
  run ends in any case. With a saved patch and no test exit code, `tc-run finalize` runs the test, until the deadline. When that gives no exit
  code either, e.g. because the node does not answer, it says why and exits 1, and can be run again.
- A signer that stops, dies, or refuses on budget or deadline while no task runs does not fail the run. The driver cuts the
  model link, refuses `send` and `follow-up` with the reason, and the run completes as usual, with its test step. While a
  task runs or is being started, or before the first one, the same event stops the run as failed (`stop.by=signer`).
- `stop`, `teardown`, the deadline, a signal or a dead node during the automatic test step cuts that step. Then that stop
  is the recorded cause and there is no test result.
- The signer ends with the run, as the last step: see "The end of the signer". `finalize` of a run that lives keeps it,
  because a follow-up may still come; the end of that run then ends it.

`stop` runs `tc_run/stops.py` `end_run`: end the tunnel and forwarder ssh, so no paid model call can start
during the slower steps, then `session.cancel`, save `patch.diff`, remove the coding, forwarder and test containers, clear the run's socket path, record `stop` in `run.json`. The driver runs the
same function itself when the tunnel ssh or the forwarder exits, when during a task the signer stops, refuses on budget or
deadline, dies, or its log cannot be read, at the run deadline (also during boot), when boot fails, when the agent
gets SIGTERM, SIGINT or SIGHUP (`stop.by` is `signal`), when no reply to `task.run` comes
within 60 s (`stop.by` is `no-reply`), when a `task.run` reply does not confirm the micro coder
(`stop.by` is `mode-check`), both on the first task and on a follow-up, and when events can no longer be read or
recorded, e.g. on a full disk (`stop.by` is `events`).
`teardown` and `cleanup` of a live run go through it too (`stop.by` is `operator`). With no live agent, `stop`, `teardown`
and `cleanup` share `ops.end_without_agent`: end the run's own tunnel and wait for its end, remove, list, record the stop.

A model call that is already open when a run stops may still be billed. The first step of a stop cuts the link to the signer, and
after that no new call gets through.

Every process of a run starts through one gate (`tc_run/gate.py`). A stop closes it first: the tunnel and the forwarder
end, a node command that boot, checkout or `finalize` has open is killed, and nothing new can start. A `finalize` cut
this way records no test result. When a command was cut, or boot had not ended, the agent removes and lists the
containers a second time before it exits. `stop`, `teardown` and `cleanup` wait up to 30 s
for an agent that is just starting, so that their request reaches it. `stop` exits 1 when the agent has not ended after 30 s. After a SIGKILL of
the agent nothing runs its stop, and the parts of the run end by themselves: see "When the driver crashes".
A failure during a stop (e.g. a full disk) is listed in `run.json` `stop.errors` and never prevents the removal; an
old `metrics.json` or `measurements.json` that cannot be replaced is renamed `*.stale.json`. A second stop during a stop returns the
first one's record. Each stop has its own test in
`tests/test_stops.py`, `tests/test_stop_paths.py`, `tests/test_live_fixes.py`, `tests/test_flow.py`, `tests/test_no_reply.py` or `tests/test_event_loss.py`. After a stop, `finalize` tests the
saved patch until the run's deadline. A stop by the deadline comes just before it, so then use 'Test a saved patch by hand'.

### When the driver crashes

A SIGKILL, a panic or the out-of-memory killer lets no code of the agent run. The kernel still closes what the agent held, and
every part of the run hangs on such a connection (#14692). Nobody has to run a command. The table has the limits by design,
counted from the agent's death. So far they were measured with stand-ins only: on the Mac the real agent and signer with a fake
node, tcode and model service; on the node only the end of the tunnel and its folder, with no real agent, signer or forwarder.

| Part | How it notices | Ends within |
|---|---|---|
| New model calls | the signer reads the end of the connection that the agent held (`signer_end.hold`) | 1 s |
| Signer | the same; it waits up to 5 s for calls in flight, then logs `stop` with the reason `driver_gone` | 10 s |
| Tunnel ssh, `signer.sock`, `$HOME/tc-runs/<run-id>/` | the ssh's stdin is a pipe that only the agent held; then the node removes the two files and the folder (`rundir.tunnel_text`) | 15 s |
| Forwarder container | `uds_forward.py` looks every 0.2 s whether the socket file exists | 15 s |
| Coding container | tcode reads the end of its pipe | 20 s |
| Test container | nothing: its own time limit ends it | the run's deadline + about 11 s |

The first five hold in the same way when the tunnel's ssh or the signer is killed with the agent. A call that the signer had
admitted before the crash can run for about 5 s more, and it is billed.

The coding container goes with the agent, so work that was not saved is lost, as before; `status` says so.
The next verb finds nothing to remove. `cleanup` proves it with the listing and writes `signer_end.by` = `the signer itself:
driver gone`. A verb that comes while the signer still ends waits up to 10 s for it and sends no signal.

What does not end this way:

- An agent that is stopped (SIGSTOP), that hangs, or that runs on a sleeping Mac: its connections stay open. Nothing ends until it
  goes on, or until the time limits: the signer after at most 30 min of an awake Mac, the containers at the run's deadline + about 10 s, the
  tunnel's text 20 s after the deadline.
- The Mac loses its power or its network: the node sees no end of any connection, so there only these time limits act. The signer
  is gone with the Mac, or cannot be reached, so no call is paid. All is gone about 30 s after the run's deadline.
  An sshd process of that connection can stay on the node until its TCP gives up; its socket file is gone, so it serves nothing.
- A signer that hangs notices nothing. It signs nothing either while it hangs; `cleanup` ends it.
- A kill in the first seconds of the boot, after the node folder was made and before the tunnel runs: the folder stays until `cleanup`.
- A kill before the agent holds its signer, which is the first thing it does in the boot, before it clones the repository: that
  signer lives until `cleanup` or its own deadline.

`tests/test_crash_end.py` has these ends, without a clean-up command, and `signer/tests/test_tc_signer.py` the signer's own.

The operator starts the signer, and tc-run ends it (#14626): see "The end of the signer".
Rule: no paid run starts while an old signer lives. `start --model live` lists the processes of this host and refuses
while any signer but its own runs, whatever its run directory, or when the list fails. Its own has the `--log` that
`--signer-log` names, with its start as the last line, so start one per run. A signer that is not in the list does not run
on this host; that says nothing about another host.

A run's records count as incomplete until the agent has proven them complete (#14192). `run.json` `records.state` starts as
`open`; only the agent's last save writes `complete`, after tcode's pipe has ended, every line of it was read, every
event is on disk with no gap in `seq`, and each task's own end came. Otherwise it writes `incomplete` and `why`. When the
agent ended without that save (a full disk, a kill), the next verb on the run, whichever it is, marks it incomplete
(`tc_run/records.py`) and ends its tunnel; a running task becomes `failed`. Calls, latency, tokens and cost of an
incomplete run are `unknown`; only the cost total can still come from a signer that has ended. Every verb prints `records incomplete: <why>` on stderr for it. `status` prints
`records=open|complete|incomplete: <why>`, or `unproven` for a run of an older tc-run. An incomplete run is no failure of
the verb: exit 1 means that the verb failed or that the mark could not be saved. The agent is taken for dead only when its
pid is gone or the lock it holds on the run directory is free, so a busy or hung agent is left alone.

`--pm-max-turns` (#14192, default 1000) is sent as `max_turns` on every `task.run` and kept in `run.json` as
`pm_max_turns`. The default is meant never to be reached: the budget or the deadline ends the run first. It covers
the PM only. tcode caps each delegated worker at 40 turns by itself, with no `task.run` field for it; a worker at
its cap fails that delegation, not the run. When a task did not end as `finished`, `status` prints tcode's own word
for it, e.g. `task.ended_as=turn_cap_exceeded`.

`--node aws` exits 2 with "not implemented"; it is the seam for Terraform
plan/apply/destroy. `--node local` runs `$TC_RUN_LOCAL_SERVE` (a JSON argv, e.g.
`["/abs/path/to/tcode", "serve", "--stdio"]`) on the Mac with no container; the tests use it with
`tests/fake_tcode.py`. It has no signer link that a stop could cut, so `start` refuses it with `--model live` or
`fake-upstream`.

Mock runs (#14140), local and on the remote node:

- `--mock-mode <m>` reaches tcode as `TCODE_MOCK_LLM=<m>`; a mode the driver does not know is refused at `start`.
- Before the agent starts, `start` reads the node's `tcode --version` with no session: locally the serve argv
  with `serve --stdio` replaced by `--version`; on the node the image's tcode in a `--rm --network none` container.
  tcode reports no list of its mock modes, so the check reads the build's source: the `<sha>` in
  `tcode <semver> (<sha> <date>)` must be in this checkout's history, and its tree must define
  `TCODE_MOCK_RECORD` and the requested mode (`tc_run/guard.py`, `RECORD_MARK`, `mode_mark`). A stale build, a sha
  this checkout does not have, or other output prints `tc-run: start refused: tcode check: ...` and exits 1.
- tcode starts with an empty credential chain: `AWS_EC2_METADATA_DISABLED=true`, `AWS_CONFIG_FILE` and
  `AWS_SHARED_CREDENTIALS_FILE` set to `/dev/null`. Locally its env holds only `PATH`, `LANG`, `LC_*`, `TERM`,
  `TZ`, `TMPDIR`, `USER`, `LOGNAME` and `SHELL` from the driver's env (no `AWS_*`, no provider key) and the values the driver sets, and its
  `HOME` and cwd are an empty `/tmp/tc-mock-home-*` directory (no `~/.env.local`, `~/.aws` or
  `~/.trusty-tools`); `teardown` removes it. On the node the container gets only the `-e` values the driver names.

Run directory: `$TC_RUNS_DIR/<run-id>/` (default
`~/.local/share/trusty-cloud/runs`), mode 0700:
`run.json`, `events.jsonl`, `transcript.json`, `patch.diff`, `recovered.diff`, `test.log`,
`metrics.json`, `measurements.json`, `agent.log`, `node.stderr`, `node.argv.log` (the remote
`docker run` argv of each container, one JSON list per line, `-e` names without values),
`template/` (only with `--template`, see 'Session templates'),
`mock-requests.jsonl` (mock runs only, see below), and `ctl.sock` (0600) while the agent lives.

## The end of the signer

tc-run ends the signer of its own run and proves that it is gone (#14626, `tc_run/signer_end.py`). It is the last step: the
model link is cut first, then the work is saved and the node cleaned, so the signer's end takes no time from them. At a
stop by the deadline it can come shortly after the run's deadline, as the signer waits up to 5 s for a call in flight. Measured on
the real node with a 300 s deadline: signer gone 1.85 s after it and about 10 min before its own expiry, containers gone 4.63 s
before it.

- Who: the agent, at every end of a run: `stop`, `teardown` and `cleanup` of a live run, the automatic end, the deadline, a
  signer that refuses, no reply, the mode check, a failed boot, a signal, a lost tunnel, forwarder or node. When the agent was
  killed, the signer ends itself ("When the driver crashes"), and the next `stop`, `teardown`, `cleanup <run-id>`, `cleanup --all`
  or `finalize` proves it, or ends a signer that did not. `status`, `watch`, `send`, `cancel` and `follow-up` never do.
- Which process: `start` records the pid from the signer's log and that process's start time in `run.json`
  `signer_process`. Right before each signal tc-run reads the process again. It signals only that pid with that start time and
  a signer's command, never by port or name. On another start time it sends nothing. When `ps` gives no answer it looks again
  for 3 s (at least twice), then sends nothing.
- `start` refuses, before any call is paid, a signer that another run in the same runs directory has recorded, and one whose
  start time it cannot record: tc-run could never end it. The boot fails when the signer does not take the agent's connection, as one
  from before #14692 (HTTP 403) or one that somebody else holds (HTTP 409): it would outlive a crash. The message says why; run `start` again.
- Whose signer: the agent holds it before anything else, and only the run that holds it, or held it, signals it (`run.json`
  `signer_held`). One that another run's driver holds (HTTP 409) is not this run's: `signer_other` has its pid and why,
  `signer_process` is empty, no verb of this run signals it, its calls are not in this run's cost, and the verbs print
  `signer=none (pid <pid> is another run's: ...)`. When the agent was killed before it asked, the verb asks the signer first.
- How: SIGTERM. The signer closes its port, waits up to 5 s for calls in flight, and logs them and its `stop` line. After 10 s
  tc-run sends SIGKILL; such a signer has no `stop` line, so the cost total stays `"unknown"`.
- Proof: no process has the pid, or the pid now has another start time and is no signer with this run's log. Nothing else counts.
- Record: `run.json` `signer_end` has `result` (`ended` or `incomplete`), `by` (`tc-run agent`, `tc-run <verb>`,
  `the signer itself: driver gone` after a crash, or `not tc-run` when it was gone with no signal of tc-run on record), `pid`, `started`, `signals` (name, time, sender), `at` (the time of the
  proof), `proof` or `why`, and `log_stop` (the signer's own `stop` line). An outside check: the pid is not in `ps`, or has
  another start time, and `signals[0].at` <= `log_stop.time` <= `at`.
- Printed: `signer=ended`, `alive (pid, port, deadline, tunnel)` or `unknown (why)`, then `signer_end=...`. While it is not
  `ended`, `fully_decommissioned=no: <why>` follows, and `stop`, `teardown`, `cleanup` and `finalize` exit 1. `status` prints
  the same and exits 0. A signer that had ended before counts as ended, with exit 0. Run the verb again: it tries again.
- Not looked at is not ended: when another verb holds the run for more than 45 s, or `run.json` cannot be read or written, the
  verb names the run and exits 1. `cleanup --all` then still ends the signers of all other runs. Only a run without a signer, and
  a `finalize` that the living agent answers, need no proof.

What stays with the operator:

- The agent is stopped or hangs, and nobody ends it: then only the signer's own deadline ends it (at most 30 min
  of an awake Mac after its start). A spent budget signs nothing more, but the signer lives until then.
- A run directory from before #14626: tc-run sends no signal and says so, with the pid. Look at it with
  `ps -ww -o pid,lstart,command -p <pid>`, then `kill <pid>`. When the log's signer started after that run, it can be a later
  run's, so tc-run names no pid.
- Another signer that was started into the log of a run: tc-run ends only the one that `start` recorded, and `signer=ended` speaks
  of that one.
- A signer that its run never held and that does not say that it is free (it does not answer, or is from before #14692): it
  can be another run's, so tc-run sends no signal and prints the pid.
- A refused `start` has no run, so its signer stays: use it for the next `start`, or end it.
- A signer on another host: the list of processes is this host's only.

## Session templates

`tc-run start --template <folder>` starts a run from a saved setup (#14197, `tc_run/template.py`). A template is a folder on
this Mac with one settings file, `template.toml`, and optionally one instructions file, `CLAUDE.md`. `templates/default/` is
the generic one: it sets no option and has short, neutral instructions. Use it as it is, or copy it and edit the copy. From
the top folder of this repository:

```
MINE="$HOME/.config/trusty-cloud/templates/mine"
if [ -e "$MINE" ]; then echo "STOP: that template is there already"
else mkdir -p "$HOME/.config/trusty-cloud/templates" && cp -R scripts/trusty-cloud/templates/default "$MINE"; fi
```

Then add `--template "$HOME/.config/trusty-cloud/templates/mine"` to the `start` command. The option takes a path: no name is
looked up, and no template is used without the option.

- `template.toml` may set `model_id`, `deadline_min`, `budget_usd`, `pm_max_turns` and `image`, each the `start` option of that
  name. Repository, commit, task, test and everything else stay arguments. A flag wins over the template, the template over
  `$TC_IMAGE`, and that over the built-in value. The limits of the flags hold for the template too.
- The budget is a hard cap with `--template`, whether the template, a flag or the built-in value set it: `start` refuses, before
  the run starts, when the `start` line in the signer's log allows more or names no budget. Start the signer with a `--budget`
  at or below it. The run ends as at any other end of its signer when another `start` line comes into that log, or when the
  agent does not find the checked one there: a new signer starts with nothing spent, even with the same budget. `run.json`
  `signer_checked` names the checked one. tc-run then ends the checked one; the other one is yours to end. A mock run has no signer and spends nothing. Without `--template`, `--budget-usd` is
  only recorded.
- `CLAUDE.md` goes to `$HOME/.claude/CLAUDE.md` on the node, outside `/work`, so it is in no patch and no tested tree. It is sent
  after the checkout and before the first task, over stdin, and read back. When it does not arrive whole, or a file of that
  name is there already, the start fails and the containers are removed.
- The instructions reach the PM only: tcode puts that file into the PM's prompt at every task, and it does not put it into the
  micro coder's. The PM may repeat parts of it when it delegates, and the coder's shell can read the file. `RealTcodeTest` in
  `tests/test_template.py` checks both prompts with a real tcode; it is skipped unless `TC_REAL_TCODE` names one.
- The repository's own instruction files come later in that prompt. tcode leaves the template's file out when a
  `claudeMdExcludes` pattern of the repository matches its path, and cuts or drops it when the repository's `CLAUDE.md` files
  are so large that all of them pass 128 KiB. The start does not fail for either; only the second is named, in a `log` event of
  the run.
- `run.json` `template` has the folder's name (not its path), the SHA-256 of each file, one hash over both, what set each option,
  and who gets the instructions. `<run-dir>/template/` keeps the bytes that were checked, and the node gets that copy, so a later
  edit of the template changes neither. The one hash is what `shasum -a 256 CLAUDE.md template.toml | shasum -a 256` prints
  there (without `CLAUDE.md` when the template has none).
- `--node local` takes a template in mock runs only, as it takes only those. The file goes to the empty home of that run,
  never to yours.

`start` refuses a template before any node command, and leaves no run directory, when:

- the folder holds anything but the two files (`.DS_Store` is ignored and never copied). A folder with `agents/` is refused, as
  agents are not supported yet;
- a file is a link or no regular file, is no UTF-8 text, or is too large (`template.toml` 4 KiB, `CLAUDE.md` 32 KiB);
- a file has a control character, a carriage return without a line feed, or a character that is not shown: zero-width,
  bidirectional and other format characters, and the Unicode line and paragraph separators. An emoji joined from several has one
  too. The variation selectors, which only choose how a character looks, are allowed;
- `template.toml` is not valid, or has another key, a table or a wrong type;
- a file has the known form of a key or token: AWS, Bedrock, Anthropic, `sk-`, GitHub, GitLab, Slack (also a webhook URL),
  Google (API key, access token, client secret), npm, PyPI, Hugging Face, Stripe live, SendGrid, Telegram, a JSON Web Token, a
  private key or an age key;
- a file has a value beside a secret's label. The labels are `key`, `token`, `secret`, `password`, `passwd`, `pwd`, `passphrase`
  and `credential`, also as the end of a longer word, and each with an `s`. The value may follow `:` or `=`, on that line or
  the next one that is not empty, also in bold or italics. Between the label and that sign, a bracket or a quote may stand, also with a
  backslash before it. Stars alone are no value, and `"$PWD":/work` is allowed;
- a file has an option whose name holds a label anywhere, such as `--password x`, `-token x` or `--dbTokens=x`, with a value after
  a blank or `=`. The name may have letters, digits, `-`, `_` and `.`. After a blank, what starts with `-` is read as the next
  option; directly after `=` it is a value;
- a file has a value in the `value:` next to a `name:` that holds a label. Both may be in either order, on one line or on two with only
  empty lines between;
- a file has a sign-in: text before `@` in the host part of a URL (`git@` alone is allowed, as in `ssh://git@host`), `Authorization: Bearer` or
  `Basic` with a value, `sig=` or `signature=` in a URL, or a name and password after `-u` or `--user` (two numbers, as in
  `docker run -u 1000:1000`, are allowed);
- a file names a private path, in any case of its letters: your home folder, `/Users/<name>`, `/home/<name>` other than
  `/home/agent`, a path from `/home/agent` with `..` in it, `/root/`, `/var/root`, `~/`, `$HOME/`, `%USERPROFILE%` or
  `C:\Users\`.

These patterns also refuse harmless text of the same form, such as `Key: use tabs`, a list with stars after `Keys:`, or the option
`--max-tokens 100`: reword it.

The refusal names the file, the rule and the line, never the text. This list is partial, and other forms pass: an unlabelled
random string, a label with more words before the value (`API_KEY_PROD=`, "the password is"), a key of a service that is not named
above. The check does not prove that no secret is there. Treat a template as given to the model and readable on the node, and put
no secret in it. The check covers the template only, not the repository or the task.

## Copies of the change

The container is removed by the deadline in any case, so while the run lives the driver copies the coder's change out of it
(#14479, `tc_run/recovery.py`) to `recovered.diff` in the run directory on this Mac.

- When: 15 s after the agent's start, then 15 s after the end of the last copy, or 4 times as long as that copy took, if
  that is more. One copy may take 300 s. Copies end when the automatic end or a stop begins. So the last whole copy is at
  most about 15 s and two copy times old, or six copy times for a slow one, and older only when copies fail. Work before
  the first copy, and changes after the last one, are lost when the save at the stop also fails.
- What: the same patch as `patch.diff`, against the pinned tree: what `git add -A` would take in `/work`, so no ignored
  file, and nothing from outside `/work`. The container has only dummy keys, so there is no credential to copy; a secret
  that a task itself writes into a file in `/work` is in the copy as it is in `patch.diff`. The run directory has mode 0700.
- How: with its own index and object folder in `/tmp` of the container and `nice -n 19`, so the coder's work tree, index and
  repository do not change. It does use some of the container's CPU and disk.
- At most 64 MiB (`recovery.PATCH_LIMIT`), for a copy, for the save at the end or at a stop, and for `finalize`. The container
  does not send a larger patch, and the driver stops reading there. It is a failed copy or save with that reason, never a
  cut one: the last good copy stays, a stop records the work as failed, and the automatic end waits as for any patch it cannot
  save. Why 64 MiB: a patch is held about three times in this Mac's memory and written to two files, so one run takes about
  200 MB of memory and 128 MB of disk for it at most, while a change of source text is far below it. A larger one is almost
  always build output that `.gitignore` does not name: ignore or delete it in `/work`, and the next try works.
- Whole or not at all: the answer ends with git's hash of the patch, which the driver checks, for a copy and for
  `patch.diff`. A failed read, a cut answer or a full disk leaves the last good copy, and is named in the record. An empty
  patch with that hash means that there are no changes, and `stop` prints `patch_saved:true (no changes)`.

A run whose change was not saved at its end is failed, whatever its tasks and its removal say. `run.json` has `work`
(`result: failed`, `why`, and `recovered`: path, bytes, tree, `at`, `age_s` before the stop, or null) and
`node_status: failed`; `metrics.json` has `run.work_status: failed` and `teardown.result: failed`. `cleanup=` still says
only whether the containers are proven gone. `stop`, `teardown`, `cleanup <run-id>` and `finalize` print
`work=FAILED: ...` with the file, its time and its age, and exit 1, each time; `cleanup --all` does so once per run.
`status` prints it and exits 0. After a kill of the agent, `stop`, `teardown` and `cleanup` do not try to save, so they
report the last copy in the same way. When the agent had saved `patch.diff` before the kill, e.g. in the test step, `run.json`
says so since that moment (`patch.tasks`: how many tasks it covers, #14626): the work counts as saved, `stop.patch_saved` is
true, and `finalize` tests that patch until the run's deadline, after it has removed the killed run's own test container. On `--node local` the work directory stays in the run directory, where `finalize`
reads it, so nothing counts as lost there. The driver never tests or applies `recovered.diff`: look at it, then use
`git apply` on the pinned SHA.

## Test a saved patch by hand

After the run's deadline tc-run starts no test on the node. The run directory has `patch.diff`, and `run.json` names the rest:
the commit (`sha`), where it is (`source_dir`: your repository, or the clone in the run directory), the test command (`test`)
and the image (`test_image`; a `--node local` run may have none).

The patch is the coder's work, so nothing of it may run on this Mac. This block writes no file of the patched tree here: it
makes the tree only inside a new, bare git repository, with none of your git settings, so no filter, hook or attribute of the
patch has an effect on this Mac, and python does not look for modules in the current directory (`-I`). It then compares the tree with the
tree id that the run recorded:

```
RUN='<run directory>'
BUNDLE=
field() { python3 -I -c 'import json, shlex, sys
try:
    value = json.load(open(sys.argv[1]))
    for key in sys.argv[2].split("."): value = value[key]
except Exception as error: sys.exit(f"cannot read {sys.argv[2]} in {sys.argv[1]}: {repr(error)}")
if type(value) is not str or value.strip() == "": sys.exit(f"{sys.argv[2]} in {sys.argv[1]} is empty or no text")
print(shlex.quote(value) if sys.argv[3:] else value)' "$RUN/run.json" "$@"; }
DIR=$(mktemp -d)
OBJECTS=$(git -C "$(field source_dir)" rev-parse --path-format=absolute --git-path objects)
bare_git() { env -i PATH="$PATH" GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_DIR="$DIR/git" \
  GIT_ALTERNATE_OBJECT_DIRECTORIES="$OBJECTS" GIT_AUTHOR_NAME=tc GIT_AUTHOR_EMAIL=tc@invalid \
  GIT_COMMITTER_NAME=tc GIT_COMMITTER_EMAIL=tc@invalid git "$@"; }
bare_git init -q --bare && bare_git read-tree "$(field sha)" &&
  { [ ! -s "$RUN/patch.diff" ] || bare_git apply --cached "$RUN/patch.diff"; } &&
  [ "$(bare_git write-tree)" = "$(field patch.tree)" ] &&
  bare_git update-ref refs/heads/test "$(bare_git commit-tree -m test "$(field patch.tree)")" &&
  bare_git bundle create -q "$DIR/test.bundle" test && BUNDLE="$DIR/test.bundle"
[ -n "$BUNDLE" ] && echo "the recorded tree is in $BUNDLE" || echo "STOP: the recorded tree was not made"
```

The second block tests it in a container of the test image on the node, with limits. Use the same shell, with `evo` from
'Pinned node host key'. Without a checked tree, a test command or an image it asks the node for nothing:

```
INNER='cd "$(mktemp -d)" && cat > test.bundle && git clone -q -b test test.bundle tree && cd tree && sh -c "$TC_TEST"'
if [ -z "$BUNDLE" ]; then
  echo "STOP: no test was run: there is no checked tree"
elif TEST=$(field test quoted) && IMAGE=$(field test_image quoted); then
  evo "TC_TEST=$TEST docker --context rootless run -i --rm --cpus 2 --memory 4g -e TC_TEST \
    $IMAGE timeout -k 10 1800 sh -c '$INNER'" < "$BUNDLE"
  echo "test exit $?"
else
  echo "STOP: no test was run: run.json gave no test command or no image, see the line above"
fi
```

An exit of 124, or of 137 after 30 min, means that the time limit ended the test. An earlier 137 means that it was killed, for
example at the 4 GB memory limit. tc-run does not record this result.

## Pinned node host key

Every ssh `tc-run` starts trusts one file only: `$TC_KNOWN_HOSTS` (default
`~/.config/trusty-cloud/known_hosts.evo`), with `UserKnownHostsFile=<that file>`, `GlobalKnownHostsFile=/dev/null`,
`KnownHostsCommand=none`, `StrictHostKeyChecking=yes` and `UpdateHostKeys=no`. `~/.ssh/known_hosts` is not read
and not changed. While the file is missing or holds no key line, `tc-run start --node evo` refuses and the
driver starts no ssh at all. An operator ssh to the node uses the same options:

```bash
export TC_KNOWN_HOSTS="${TC_KNOWN_HOSTS:-$HOME/.config/trusty-cloud/known_hosts.evo}"
# evo <remote command>: an operator ssh to the node, with the driver's host-key options
evo() { ssh -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o UpdateHostKeys=no -o UserKnownHostsFile="$TC_KNOWN_HOSTS" -o GlobalKnownHostsFile=/dev/null -o KnownHostsCommand=none -- "$TC_NODE_HOST" "$@"; }
```

The file is written only from a host key read at the node's own console. `ssh-keyscan` alone trusts whatever
answers on the network, so its output is only a candidate, written when its fingerprint matches the console's.

1. At the node's console (not over ssh): `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`. Write down the
   `SHA256:` fingerprint.
2. On the Mac:
   ```bash
   H=$(ssh -G "$TC_NODE_HOST" | awk '$1 == "hostname" {print $2}')   # -G prints the config; it connects nowhere
   C=$(mktemp)
   ssh-keyscan -t ed25519 "$H" 2>/dev/null > "$C"              # a candidate only
   ```
3. In the same shell, put the fingerprint from step 1 in `F` and run the block. It installs the candidate only when
   the candidate is one line with exactly that fingerprint, and it removes the candidate either way. On `MISMATCH`,
   stop.
   ```bash
   F='SHA256:<from the console>'
   mkdir -p -m 700 "$(dirname "$TC_KNOWN_HOSTS")"
   [ -n "$F" ] && [ "$(grep -c . "$C")" = 1 ] && [ "$(ssh-keygen -lf "$C" | awk '{print $2}')" = "$F" ] && install -m 600 "$C" "$TC_KNOWN_HOSTS" || echo "MISMATCH: stop and report"; rm -f "$C"
   ```

## How it works

- `start` writes `run.json` and spawns a detached agent (`tc-run _agent`).
  The agent holds the ssh pipe to the container's stdin and stdout, which
  carry `tcode serve --stdio` JSON-RPC. `start` prints the run id once the
  first task runs and its events arrive (`run.json` `boot_done`). It exits 1 when the run fails before
  that, also after the session has started.
- Events: over stdio the stream is `session.attach` (ring replay, then
  `session.event` notifications); `session.events` is socket-only in tcode.
  The agent appends each envelope once, by rising `seq`, to `events.jsonl`;
  `watch --after-seq N` resumes from there.
- `task.run` always sends `coder_mode: "micro"`, `project: /work`, and pins
  `pm_model` and `model_override` to `bedrock/<model-id>`, with
  `deadline_secs` set to the time left.
- Mode check: every `task.run` reply, first task and follow-up, must hold `coder_mode: "micro"`. With the key
  missing, null or another value (a tcode from before the field ignores the request), the task is `failed`, the run
  is ended (`stop.by` is `mode-check`), and `start` or `follow-up` exits 1 and says what was asked and what came back.
- PM history: the driver starts every `tcode serve`, on the node and locally, with `TCODE_CADENCE_TURNS=0`, which
  turns off tcode's compaction every 8 PM turns. Its two size limits stay, so a long history is still compacted.
- Checkout: the Mac makes a binary diff from the empty tree to the pinned
  SHA (from a local path, or a bare clone of the URL in the run dir) and
  streams it into `docker exec -i <container> sh -c 'git apply --index'` in
  `/work`, then commits it as a base. The image has git but no tar, and
  `docker cp` would write the files as root; this way user `tc` owns them.
  `measurements.json` records the pinned and checked-out tree ids.
- Finalize: the binary git diff of `/work` against the pinned tree, untracked files and the coder's own commits
  included, is `patch.diff`; `git write-tree` gives the patched tree id. When it cannot be read, `finalize` exits 1. The test does NOT run in
  the coding container. On the node it runs in a second container from
  `--test-image`; `start --node evo` refuses without that image, and so does
  `finalize` for a saved run that has none. `--node local` runs it on this host:
  the pinned SHA plus the patch are rebuilt there, its tree id is printed,
  and `--test` runs. `metrics.json` records the exit code and both tree ids
  (`tree.tested_matches_patched` in `measurements.json`). A second finalize
  writes nothing. The test step needs `git`, `tar`, `sh` and `mktemp`, and in a `--test-image` also `timeout` with `-k`
  (GNU coreutils, which the image of `test-image/Dockerfile` has) and `date`; without `timeout` no test runs, and it has no exit code.
- Live model: `--model live --signer-url <url>` passes
  `AWS_ENDPOINT_URL_BEDROCK_RUNTIME=<url>`, `AWS_REGION` and the dummy keys
  `tc-dummy`. The driver never reads, writes or passes a real credential;
  the signer outside the container signs.
- Live on the node, the driver also owns the signer link:
  the per-run directory `$HOME/tc-runs/<run-id>/` on the node, the removal of
  that run's own stale `signer.sock` path before the `-R` bind, the
  Studio-side tunnel ssh (started by the agent, pid in `run.json` as
  `tunnel_pid`, watched until it exits), and the forwarder sidecar
  `tc-<run-id>-fwd`. The
  driver starts the tunnel itself rather than taking a pid, so the socket
  path, the stale-path removal and the pid always belong to this run.
  `--signer-url` must be `http://127.0.0.1:<port>`: the sidecar listens
  there in the coder's network namespace. `--signer-log` is the signer's
  log on the Studio, which the agent tails.
- Limits: `--cpus` and `--memory` go to `docker run` for the coding container and the
  `--test-image` container. The deadline is enforced three times: `deadline_secs`
  in tcode; the agent stops the run (cancel, patch, removal) `driver_lead_s`
  (min(60 s, deadline/10)) before it; and inside the container, where the driver
  passes `TC_DEADLINE_S` and `TC_KILL_GRACE_S=10` and `container/start.sh` runs
  `timeout -k 10 <s> tcode serve --stdio` (the sidecar and the test run under the same
  `timeout`). That last one holds when the Studio loses the node. When a stop cannot
  reach the node, `run.json` and `measurements.json` say `cleanup: unproven` and
  `metrics.json` `teardown.result: failed`; `tc-run cleanup` settles it.
- Measurements, every 5 s: `docker stats --no-stream` (CPU %, memory),
  `/sys/fs/cgroup/cpu.stat` (`nr_periods`, `nr_throttled`,
  `throttled_usec`) and `/sys/fs/cgroup/memory.peak` in the container. Model-call latency comes from `LlmResponded`. Phase wall times:
  start (start to checkout done), model (sum of task durations), test.

## metrics.json and measurements.json

`metrics.json` is exactly schema 1, with no extra key, so `RunResult` parses
it unchanged. It is validated before every write (`tc_run.metrics.validate`).
The node's `compute_usd` is `0.0` (an owned host). `pm_usd` and `coder_usd` come
from the transcript's per-turn `cost_usd`, and are `"unknown"` when tcode
does not price a turn; `cost_basis` is then `price-table`.

A run with a signer takes its cost from the signer's log instead (#14193, `tc_run/signer_cost.py`, `cost_basis: signer`).
`model_usd` is the sum of the `cost_usd` of its `call` lines, to 6 decimals. It is `"unknown"` while a call can still be
missing: until the signer has stopped with no call in flight and a spend equal to that sum. The AWS client can leave a
stalled attempt and try again inside one call of tcode, so tcode's own events do not prove that nothing is open. Until then
no cost of a role is given and `is_final` is false. A signer that was killed leaves no `stop` line, so the total stays
`"unknown"`. `known_usd` holds the sum so far, without the calls booked at their worst case. The log names no role, so
`pm_usd` and `coder_usd` come from matching each call's four token counts to tcode's `llm_responded` events; they are
`"unknown"`, never 0, when a call cannot be matched. A stop first ends the signer and then
writes `metrics.json`, so the total is in it. When only a later end is seen, the `status` that prints `signer=ended` writes it.
A call still open 5 s after the signer's SIGTERM is not in its log: the total stays `"unknown"`, and AWS may bill that call.

`measurements.json` (its own `schema_version: 1`) holds what schema 1 has
no field for: `upstream` (bedrock, fake, none), `cleanup` (result, by,
detail, at), container limits, peak CPU and memory, cgroup `memory.peak`,
throttling, every model call's latency, latency p50/max/sum, phase wall
times (start, model, test), the tree ids, and the test step. Both files are
written together; unknown is the string `"unknown"`.

## Rehearsal on the node (mock model)

Mock modes are fixed per container (`TCODE_MOCK_LLM`). In mock mode the driver also sets
`TCODE_MOCK_RECORD=/home/agent/mock-requests.jsonl` (outside `/work`, so the patch never holds it):
tcode appends one JSON line per model request (`call`, `agent` pm|coder, `model`, `tools`, and
every message's `role`, `content`, `tool_call_id`). The driver copies it to
`<run-dir>/mock-requests.jsonl` when it saves the patch, at `stop` or `finalize`.

`echo-edit` (run A) delegates to the micro coder, whose one bash call appends `tc-mock-edit`
to `tc_mock_edit.txt` and then sleeps 10 s while the PM waits on the delegation. A `send` in
those 10 s is in the PM's next request; check it in `mock-requests.jsonl`. `send --after-event
tool_started:bash` waits in `events.jsonl` for the coder's bash call to start, then sends. The patch adds
`tc_mock_edit.txt`. `echo-wait` (run B) has turn boundaries, which a cancel and a follow-up
need; it lasts about 10 s (five 2 s slices).

```
export TC_NODE_HOST=node.example.invalid   # required for --node evo: the ssh host name of the node
IMG=trusty-cloud-node:<sha12> TEST_IMG=trusty-cloud-test:<short>   # see 'Test image'
REPO=https://github.com/<owner>/<public-repo>.git SHA=<sha>
# Run A: delegation, the coder's edit, and a steer in the next PM request
A=$(scripts/trusty-cloud/tc-run start --node evo --image $IMG --test-image $TEST_IMG --repo $REPO --sha $SHA \
      --task "add a hello file" --test "test -f tc_mock_edit.txt" --mock-mode echo-edit --cpus 2 --memory 2g)
scripts/trusty-cloud/tc-run send $A "use tabs" --after-event tool_started:bash   # once the coder's bash starts
scripts/trusty-cloud/tc-run watch $A --follow
scripts/trusty-cloud/tc-run finalize $A
RUNS=${TC_RUNS_DIR:-$HOME/.local/share/trusty-cloud/runs}
grep -c . $RUNS/$A/mock-requests.jsonl             # 4: pm, coder, coder, pm
grep -n '"use tabs"' $RUNS/$A/mock-requests.jsonl  # line 4 only, a pm request
scripts/trusty-cloud/tc-run teardown $A
# Run B: send, stop, follow-up
B=$(scripts/trusty-cloud/tc-run start --node evo --image $IMG --test-image $TEST_IMG --repo $REPO --sha $SHA \
      --task "wait" --test "true" --mock-mode echo-wait --cpus 2 --memory 2g)
scripts/trusty-cloud/tc-run send $B "use tabs"
scripts/trusty-cloud/tc-run cancel $B
scripts/trusty-cloud/tc-run follow-up $B "finish now"
scripts/trusty-cloud/tc-run watch $B --follow
scripts/trusty-cloud/tc-run status $B
scripts/trusty-cloud/tc-run finalize $B
scripts/trusty-cloud/tc-run finalize $B   # writes nothing
scripts/trusty-cloud/tc-run teardown $B
```

## Test image

The test step's image is `test-image/Dockerfile`: `python:3.12-slim` pinned by digest, git, and uv 0.12.23
checked against its SHA-256. No secret goes in it. Build it on the node (the digest placeholder must be filled
first; `build.sh` refuses until then) and pass the printed tag as `--test-image`:

```
scripts/trusty-cloud/test-image/build.sh     # prints trusty-cloud-test:<short>
```

`<short>` is the first 12 hex digits of the Dockerfile's git blob id. For the live run, `--test` is
`uv sync --frozen && uv run --frozen pytest -q -p no:cacheprovider`.

## Tests

```
cd scripts/trusty-cloud && python3 -I -m unittest discover -s tests -t . -v
python3 -I -m unittest discover -s scripts/trusty-cloud/signer/tests -v
```

No docker, ssh or tcode build is needed; `timeout` (coreutils) is. `tests/test_stops.py` proves each stop control offline;
`tests/test_stop_paths.py` a stop at every boot step, the kills and signals (through `tests/fake_evo.py`);
`tests/test_recovery.py` a save that hangs at five kinds of stop, and the copies;
`tests/test_test_limit.py` the test container's own limit; `tests/test_signer_end.py` and
`tests/test_signer_end_guard.py` the end of the signer on each path, and the signals that must not be sent; `tests/test_manual_test.py` the manual test above;
`tests/test_template.py` the session templates;
`tests/test_live_fixes.py` proves the fake-upstream refusals, the container deadline (`start.sh` with a
stand-in `timeout`), the unproven-cleanup stop and `tc-run cleanup` (through `tests/fake_ssh.py`), and that
no node argv, env, log or run file holds the credential.
