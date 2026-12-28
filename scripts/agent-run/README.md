# agent-run: one agent run on a node

Issue: [#14589](https://github.com/bobmatnyc/trusty-tools/issues/14589). Python 3.11+ here, stdlib only. The node needs
Linux with cgroup v2, a systemd user session, `bwrap`, `git`, `tar` and `python3`.

```
agent-run start --place evo --repo PATH --sha SHA --task-file F --model-socket SOCK
                (--agent-exe NODE_PATH | --agent-file LOCAL_PATH) [--agent claude-bash] [--model ID]
                [--wall-s 3600] [--cpus 4] [--mem 8G] [--silence-s 30] [--keep-s 3600]     # prints the run id
agent-run status RUN_ID     # what is known here, one JSON line
agent-run stop RUN_ID       # stops the agent, waits, prints the result
agent-run result RUN_ID     # prints the result; fetches and cleans up itself when the first process is gone
```

`TC_NODE_HOST` (required) and `TC_KNOWN_HOSTS` name the node and its pinned key file, as for `scripts/trusty-cloud`.
Runs are in `$AGENT_RUNS_DIR`, default `~/.local/share/agent-run/runs`. The model is reached only through the unix
socket `SOCK`; whoever serves it holds the credential and sets the cost limit. `agent-run` has no cost limit.

## Result

`run_id`, `status`, `detail`, `exit_code`, `work`, `patch`, `log`, `wall_s` (`setup`, `agent`), `tokens` (`input`,
`output`, `cache_read`, `cache_write`), `cost_usd`, `cleanup` (`result`, `left`, `detail`). A value that was not measured
is `"unknown"`, never 0. Tokens and cost are the agent's own report, not a bill.

- `status`: `running`, `ok`, `agent_error`, `timeout`, `cancelled`, `unreachable` (the link was lost), `setup_error`,
  `lost` (the work is gone), `kill_failed`.
- `work`: `saved`, `lost`, `none` (the agent never started), `not collected` (call `result` again).
- `cleanup.result`: `clean` only after a look at the node that saw nothing; `left`; `not proven` when the look failed.
- Exit code: 0 ok and clean, 1 another end, 2 refused, 3 still running, 4 ok but not proven clean.

After a lost link the node ends the agent, keeps the patch and log for `--keep-s`, then deletes them. Files that the
repository ignores are not in the patch.

## Tests

`cd scripts/agent-run && python3 -m unittest discover -s tests -t .` uses a stand-in node. The same flow on the real node,
with the fake model and the fake agent: `AGENT_RUN_TEST_REAL=1 TC_NODE_HOST=<host> python3 -m unittest tests.test_flow`.

Not proven until that run: the bwrap blocks (home, keys, other repositories, network), the real control group kill, the
CPU and memory limits, `ssh -R` to the node. Not proven at all yet: Claude Code itself in this sandbox, a real model.
