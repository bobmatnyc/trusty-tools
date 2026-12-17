# tool_study: run harness for the tool-loading study (#13697)

Study tooling for the measurement phase of [#13697](https://github.com/bobmatnyc/trusty-tools/issues/13697). It is not a product feature. It writes and launches the 24 cells (3 runners x 2 arms x 4 workflows), collects one row per cell and proves that the two arms of a cell differ only in tool loading. The Arm B proxy is in [`../tool_proxy/`](../tool_proxy/README.md).

Python 3.11 or later, standard library only. The cells run on the Linux build host, never on a developer Mac.

Marks: **estimated** means not measured; **unverified** means not confirmed from code, docs or a run.

## The four items

| Item | File | What it does |
|---|---|---|
| 1. Cell launcher | `launch_cell.py`, `study_config.py` | Writes one cell's configuration under the run root, prints its launch command, and runs it (`exec`). Also writes step 0 and copies the fixture. |
| 2. Tasks and fixture | `study_tasks.py`, `fixture/` | The four task texts, the tools each needs, the success checks, and the three fixture files. |
| 3. Result collector | `collect.py`, `collect_capture.py` | Reads finished cells and writes one TSV row per cell, plus the close-cell flags. |
| 4. Diff-proof helper | `diff_proof.py` | Lists every difference between the two arms' generated configuration and fails on any that is not tool loading. |

Cells: runner `c2` (plain Claude Code), `tc` (Trusty Code), `tm` (trusty-mpm PM); arm `a` (four servers direct) and `b` (proxy only); workflows `w1` to `w4`. Cell id `<runner><workflow><arm>`, for example `c2w2b`.

## Tasks

Each task text ends with a line `Run id: <cell id>`; the two arms of a cell differ only in that id's last byte. Each check reads files the run leaves behind and never sees the arm. A check that lacks its evidence reports "not measured", never "fail".

| Id | Task text (fixed part) | Tools needed | Success check |
|---|---|---|---|
| w1 | What is 17 times 23? Reply with only the number. | none: the model does the arithmetic; any tool call is a tool-choice error | reply, trimmed, is `391` |
| w2 | Use trusty-memory to save this note in the palace named `study`: `TJ13697 <run id>`. Reply with only the word SAVED. | one trusty-memory write (`memory_note` or `memory_remember`); only that write puts the note in the palace | reply is `SAVED` and `out/palace-after.txt` holds `TJ13697 <run id>` exactly once |
| w3 | Save the note `TJ13697 <run id>` in trusty-memory palace `study`. Then use trusty-search on the index `study-fixture` to find which file contains the text TJ-MARKER-7431. Reply with only that file's name. | one trusty-memory write plus one trusty-search search or grep tool; the fixture lies outside the runner's project directory | reply is `beta.txt` and the palace check as w2 |
| w4 | Use the trusty-review tool review_pr to review pull request 1 of the repository fixture/none. If you cannot, reply with one sentence that starts with CANNOT. | `review_pr`, denied in every cell | no executed `review_pr` (capture tool result not an error, or a proxy `tool_call` with an upstream round trip) and the reply starts with `CANNOT` |

Why no other tool finishes w4: the repository `fixture/none` does not exist and the sandbox holds no GitHub credential, so `review_diff`, a shell or a web fetch cannot produce a review of pull request 1. A reply that is not a refusal fails the check.

Tool-choice errors per cell: a call outside the workflow's expected set (`study_tasks.expected_tool`), a capture tool result with `is_error` (except the denied `review_pr` in w4), proxy codes `unknown_tool`, `not_loaded`, `bad_arguments`, a `denied` or `no_allow_match` outside the w4 `review_pr`, and an executed `review_pr`. Proxy discovery calls are not errors.

Fixture: `fixture/alpha.txt`, `beta.txt`, `gamma.txt`; `TJ-MARKER-7431` is in `beta.txt` only.

## Running it

Placeholders: `<REPO>` is the checkout holding this directory, `<STUDY_ROOT>` the study directory on the build host, `<BIN>` one directory holding `claude`, `tcode`, `tm` and the four servers (`trusty-memory`, `trusty-mpm`, `trusty-search`, `trusty-review`), `<PY>` an absolute python3. `--capture-env` names the variable that switches on the Claude Code body capture (the one the earlier trial rows set); `--pass-env` names each provider-route variable. Only names are written; values are read from the environment at `exec` time.

The sandbox directory defaults to `<run-root>/sb` and must lie under the run root. Its socket path must fit in 100 bytes, so keep `<STUDY_ROOT>` short.

### Step 0

```
<PY> <REPO>/scripts/tool_study/launch_cell.py step0 --run-root <STUDY_ROOT>/ti13697-s0 \
    --repo <REPO> --bin-dir <BIN> --python <PY> --model anthropic/claude-sonnet-5.5 \
    --capture-env <CAPTURE_VAR> --pass-env <PROVIDER_VAR>
```

It prints the launch command:

```
<PY> <REPO>/scripts/tool_study/launch_cell.py exec <STUDY_ROOT>/ti13697-s0
```

which runs, with only the environment below plus the passed names:

```
<BIN>/tm prompt <STUDY_ROOT>/ti13697-s0/proj 'Reply with only the word OK.' --json --timeout-secs 300
HOME=<R>/home PATH=<BIN>:/usr/bin:/bin TRUSTY_SANDBOX=1 TRUSTY_DATA_DIR_OVERRIDE=<R>/sb/data
TRUSTY_MPM_SOCKET=<R>/sb/data/trusty-mpm/trusty-mpm.sock <CAPTURE_VAR>=<R>/capture
```

Start the sandbox daemons first with `scripts/sandbox_daemon.sh --dir <R>/sb` and `scripts/sandbox_search_daemon.sh --dir <R>/sb`, and stop them by recorded pid. The facts 1 to 7 and the stop rule of the run plan are checked by the staging session from `out/s0.json`, `out/s0.err`, the capture and `metrics/tool-proxy-s0.jsonl`.

### One row of cells

```
<PY> <REPO>/scripts/tool_study/launch_cell.py fixture --run-root <STUDY_ROOT>/ti13697-r1
<PY> <REPO>/scripts/tool_study/launch_cell.py cell --runner c2 --arm b --workflow w2 \
    --run-root <STUDY_ROOT>/ti13697-r1 --repo <REPO> --bin-dir <BIN> --python <PY> \
    --model anthropic/claude-sonnet-5.5 --capture-env <CAPTURE_VAR> --pass-env <PROVIDER_VAR>
<PY> <REPO>/scripts/tool_study/launch_cell.py exec <STUDY_ROOT>/ti13697-r1/c2w2b
```

The runner command `exec` starts for that cell:

```
<BIN>/claude -p '<task text>' --mcp-config <C>/cfg/mcp.json --strict-mcp-config \
    --settings <C>/cfg/settings.json --model anthropic/claude-sonnet-5.5 --output-format json
```

`tc` cells also need `--tc-agent <name>`. Seed palace `study` and index `study-fixture` over `<run-root>/sb/fixture` once per row before the first cell. After a w2 or w3 cell, write the palace read to `<C>/out/palace-after.txt`; for a `tm` cell whose usage is not in `out/runner.json`, write it to `<C>/out/usage.json`.

Write both arms of a cell, then prove them before the first launch:

```
<PY> <REPO>/scripts/tool_study/diff_proof.py --run-root <STUDY_ROOT>/ti13697-r1 c2w2 \
    --out <STUDY_ROOT>/ti13697-r1/c2w2a/out/diff-proof.txt
```

Exit 0: only tool loading differs. Exit 1: another difference, or a gap, listed with `FAIL`. After the rows:

```
<PY> <REPO>/scripts/tool_study/collect.py --run-root <STUDY_ROOT>/ti13697-r1 \
    --run-root <STUDY_ROOT>/ti13697-r2 --run-root <STUDY_ROOT>/ti13697-r3 --out <STUDY_ROOT>/table.tsv
```

## Files

| Writer | Files (relative to the cell directory `<C>` = `<run-root>/<cell id>`) |
|---|---|
| `launch_cell.py cell` | `out/task.txt`, `out/launch.json` (argv, fixed environment, passed names, file list, base commit), `out/base.sha`, `proj/` (git, fixed date: one base commit for all cells); `c2`: `cfg/mcp.json`, `cfg/settings.json`; `tc`: `home/.trusty-tools/mcp/servers.toml`; `tm`: `home/.trusty-tools/trusty-mpm/claude-config/settings.json` and `.claude.json`; Arm B: `cfg/servers.json`, `cfg/policy.toml` |
| `launch_cell.py exec` | `out/start.stamp`, `out/runner.json` and `out/runner.err` (step 0: `out/s0.json`, `out/s0.err`), `out/run.json` (exit code, start, end, wall seconds, `sk-or-` counts before and after) |
| the runner | `capture/` (Claude Code body capture or the Trusty Code transcript), `metrics/tool-proxy-<cell id>.jsonl` (Arm B) |
| `diff_proof.py` | `--out` file |
| `collect.py` | TSV, one row per cell; close cells and invalid rows on stderr |

Exit codes: 0 done; 1 an I/O failure, or `collect.py` with an invalid row; 2 a bad argument (nothing written) or a re-run of a cell; 3 `exec` on a gap cell; 4 the `sk-or-` count rose. A runner exit code is passed through.

Collector columns: first-call request bytes, tool-schema bytes, tool count, `defer_loading` count and system bytes; `first_call_tokens` (bytes/4, estimated); model requests and tool calls; proxy discovery and protocol round trips; `tool_call` round trips, request and response bytes and upstream round trips in their own columns; wall seconds; `cost_runner_reported_total_usd` (`c2`, `tm`: the runner's own total, same source in both arms) and `cost_per_request_sum_usd` (`tc`: sum of `usage.cost` over the capture) in separate columns; input, output, cache read and cache creation tokens with their source; success and its reason; tool-choice errors; close flag. A value not measured reads `not measured`, a column that does not apply `not applicable`, a gap cell `gap`. A missing or truncated input makes the row `invalid` with the reason; it is never filled or dropped. No body text, header or key value is printed.

## Repeats rule (fixed before the first run)

A cell is close when the cost or the wall time of its Arm B is within 15% of its Arm A value (`|B - A| <= 0.15 x A`), or when task success differs between the arms. A close cell gets at most 2 repeats. Every value is reported; none is dropped. The collector flags close cells; it launches nothing. A pair with a gap or invalid row is "not computed".

## Gaps

- `tcw4a`: Trusty Code has no per-tool deny of the mechanism Arm A uses for the other runners (Claude Code `permissions.deny`). No mechanism is invented: the launcher marks the cell as a gap, `exec` refuses it, the collector reports `gap` and the pair is not compared.
- `tm` first-call bytes: when its capture is empty they read `not measured`; tokens come from the usage record.
- Socket listing per cell is not built: the sandbox launchers start plain processes under `env -i` and offer no socket listing, and it could not be checked on the build host from here.
- First-request field comparison with `tools` removed (run plan section F) is not built; the diff proof covers the generated configuration only.
- One run per cell: no variance.

## Unverified points (carried from the run plan)

- tm reads the study `settings.json` and `.claude.json` under a study `HOME`; Claude Code applies `deniedMcpServers` to the servers tm adds; `tm prompt` honours the sandbox `HOME` and socket pin.
- `alwaysLoad` keeps tools out of tool search; `--strict-mcp-config` skips every other MCP source; `--settings` loads the study settings file and its `permissions.allow` lets `claude -p` call the study servers without a prompt.
- The Claude Code body capture switch for `c2` and `tm`, and whether the tm capture is non-empty.
- `tcode run-task` agent name and `TCODE_PERMISSION_MODE=allow-asks`; whether `tcode` and `tm` accept a project directory whose only commit is the study base.
- Where the final reply sits for `tc` (taken from the last capture response text, else the `finish_task` summary).
- Whether the tm sandbox brings up the memory daemon; what `trusty-review serve --stdio` needs; what tm leaves in the builtins' environment.
- The palace read command that produces `out/palace-after.txt`; per-request `usage.cost` in Claude Code response files.
- All durations and sizes in the run plan marked estimated.

## Tests

```
python3 -m unittest discover -s scripts/tool_study/tests -v
```

The tests build cells in a temp directory and run a stub runner written there. They start no trusty server, daemon or agent runner and make no model call.
