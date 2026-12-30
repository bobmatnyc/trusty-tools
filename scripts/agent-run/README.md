# agent-run: one agent run on a node

Issue: [#14589](https://github.com/bobmatnyc/trusty-tools/issues/14589). Python 3.11+ here, stdlib only. The node needs
Linux with cgroup v2, a systemd user session, `bwrap`, `git`, `tar` and `python3`.

```
agent-run start --place evo --repo PATH --sha SHA --task-file F --model-socket SOCK
                (--agent-exe NODE_PATH | --agent-file LOCAL_PATH) [--agent claude-bash] [--model ID]
                [--wall-s 3600] [--cpus 4] [--mem 8G] [--silence-s 30] [--keep-s 86400]
                [--box-limit 20G] [--patch-limit 64M] [--disk-free 5G]                     # prints the run id
agent-run status RUN_ID     # what is known here, one JSON line
agent-run stop RUN_ID       # stops the agent, waits, prints the result
agent-run result RUN_ID     # prints the result; fetches and cleans up itself when the first process is gone
```

`TC_NODE_HOST` (required) and `TC_KNOWN_HOSTS` name the node and its pinned key file, as for `scripts/trusty-cloud`.
Runs are in `$AGENT_RUNS_DIR`, default `~/.local/share/agent-run/runs`. The model is reached only through the unix
socket `SOCK`; whoever serves it holds the credential and sets the cost limit. `agent-run` has no cost limit.

## Result

`run_id`, `status`, `detail`, `exit_code`, `work`, `missing`, `ignored` (at most 50 names each, with `missing_count` and
`ignored_count`), `kept_until`, `patch`, `log`, `wall_s` (`setup`, `agent`), `tokens` (`input`,
`output`, `cache_read`, `cache_write`), `cost_usd`, `cleanup` (`result`, `left`, `detail`). A value that was not measured
is `"unknown"`, never 0. Tokens and cost are the agent's own report, not a bill.

- `status`: `running`, `ok`, `agent_error`, `timeout`, `cancelled`, `unreachable` (the link was lost), `setup_error`,
  `size_limit` (box, log or free disk), `lost` (the work is gone), `kill_failed`.
- `work`: `saved`, `saved_except_ignored` (`ignored` names files that the repository ignores), `partial` (`missing` names
  what a patch cannot hold: fifos, names git refuses, too large files, the `.git` of a nested repository, ignore
  rules over 16 MiB), `lost`, `none` (the agent never started), `not collected` (call `result` again).
- `cleanup.result`: `clean` only after a look at the node that saw nothing; `left`; `not proven` when the look failed.
- Exit code: 0 ok, nothing missing and clean, 1 another end, 2 refused, 3 still running, 4 ok but not proven clean.

After a lost link the node ends the agent and keeps patch and log for `--keep-s`; the caller's side asks again until then.
The limits are looked at about every second or slower on a big tree, so a fast writer can pass them for a moment.
After the end the node writes at most 5 times `--patch-limit` and 256 MiB (576 MiB by default) to save the work. It does not
start or go on when less than `--disk-free` would stay free; then the work is `lost` and `detail` says why. Of a log over
64 MiB the end is kept, and its first line says so; cutting a log with holes can take 64 MiB more, and is left out when
the disk has no room for it.
The log is the agent's own word: it can change it, and with it the tokens and the cost.

## Tests

`cd scripts/agent-run && python3 -m unittest discover -s tests -t .` uses a stand-in node. The same tests on the real node,
with the fake model and the fake agent, and those that need it: `AGENT_RUN_TEST_REAL=1 TC_NODE_HOST=<host> python3 -m
unittest -v tests.test_real_node tests.test_flow tests.test_hostile`.

One run on the real node, 2026-12-30, commit `78e68c7d5a`, with the fake model and the fake agent: 40 tests, 26 passed,
0 failed, 14 skipped (13 call the node program on the caller's machine, 1 would take the node off the network). It showed:

- Sandbox: every way out that `test_the_sandbox_blocks_each_way_out` tries was blocked, among them home, keys, other
  repositories, a network connection and a name lookup.
- Kill: a child in its own session ends with the agent, at the time limit, on `stop`, after a lost link, and when the
  supervisor is killed (`test_flow`, `test_a_killed_supervisor_leaves_no_agent_and_the_folder_goes_after_keep_s`).
- Limits: with `--mem 256M` a program that wants 400 MiB is stopped; with `--cpus 0.5` two busy processes together get
  less than 3 s of CPU time in 4 s (`test_real_node`).
- Socket forwarding: the fake agent reaches the fake model through `ssh -R` (`test_the_work_and_the_figures_come_back`), and
  the socket's folder is open to the node's user only (`test_the_model_socket_is_the_node_users_only`).

Not proven yet: Claude Code itself in this sandbox, a real model.
