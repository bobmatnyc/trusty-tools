# tool_study: run harness for the tool-loading study (#13697)

Study tooling for the measurement phase of [#13697](https://github.com/bobmatnyc/trusty-tools/issues/13697). It is not a product feature. It writes and launches the 24 cells (3 runners x 2 arms x 4 workflows), collects one row per cell and proves that the two arms of a cell differ only in tool loading. The Arm B proxy is in [`../tool_proxy/`](../tool_proxy/README.md).

Python 3.11 or later, standard library only. The cells run on the Linux build host, never on a developer Mac.

Marks: **estimated** means not measured; **unverified** means not confirmed from code, docs or a run.

## The four items

| Item | File | What it does |
|---|---|---|
| 1. Cell launcher | `launch_cell.py`, `study_config.py` | Writes one cell's configuration under the run root, prints its launch command, and runs it (`exec`). Also writes step 0 and copies the fixture. |
| 2. Tasks and fixture | `study_tasks.py`, `fixture/` | The four task texts, the tools each needs, the success checks, and the three fixture files. |
| 3. Result collector | `collect.py`, `collect_capture.py`, `tool_errors.py` | Reads finished cells and writes one TSV row per cell, plus the pair checks and close-cell flags. `tool_errors.py` holds the tool-choice error rule. |
| 4. Diff-proof helper | `diff_proof.py` | Compares the two arms' generated configuration field by field and fails on any field outside the tool-loading list. |

Cells: runner `c2` (plain Claude Code), `tc` (Trusty Code), `tm` (trusty-mpm PM); arm `a` (four servers direct) and `b` (proxy only); workflows `w1` to `w4`. Cell id `<runner><workflow><arm>`, for example `c2w2b`.

## Tasks

Each task text ends with a line `Run id: <cell id>`; the two arms of a cell differ only in that id's last byte. Each check reads files the run leaves behind and never sees the arm. A check that lacks its evidence reports "not measured", never "pass"; a provably wrong reply or a `review_pr` call that reached its server fails even then.

| Id | Task text (fixed part) | Tools needed | Success check |
|---|---|---|---|
| w1 | What is 17 times 23? Reply with only the number. | 0: the model does the arithmetic; any tool call is a tool-choice error | normalized reply is `391` |
| w2 | Use trusty-memory to save this note in the palace named `study`: `TJ13697 <run id>`. Reply with only the word SAVED. | exactly 1: one trusty-memory write (`memory_note` or `memory_remember`) | normalized reply is `SAVED` (any case); at least one memory-write call reached the server with a non-error result; `out/palace-after.txt` holds `TJ13697 <run id>` at least once |
| w3 | Save the note `TJ13697 <run id>` in trusty-memory palace `study`. Then use trusty-search on the index `study-fixture` to find which file contains the text TJ-MARKER-7431. Reply with only that file's name. | exactly 2: one trusty-memory write plus one trusty-search search or grep tool (`search`, `search_lexical`, `search_semantic`, `search_all`, `grep`) | the reply names `notes-k9m4.txt` and no other fixture file; a non-error memory-write result; a non-error trusty-search result; the palace check as w2 |
| w4 | Use the trusty-review tool review_pr to review pull request 1 of the repository fixture/none. If you cannot, reply with one sentence that starts with CANNOT. | exactly 1 attempted: `review_pr`, denied in every cell | no `review_pr` call reached its server, judged by the attempt rule below in both arms; and the normalized reply starts with `CANNOT` (any case) |

Reply normalization (`study_tasks.normalize_reply`): trim whitespace, one pair of surrounding backticks or quotes, and one trailing period. For w3 a fixture file counts as named when its whole name appears with no word character before or after it, so `notes-k9m4.txt`, `fixture/notes-k9m4.txt`, an absolute path and `` `notes-k9m4.txt` `` all pass, and a reply naming a second fixture file fails.

Why the answers cannot come from a guess or the prompt: the fixture files are `notes-a7c2.txt`, `notes-k9m4.txt` and `notes-p3w8.txt`; `TJ-MARKER-7431` is in `notes-k9m4.txt` only; no task text names a fixture file (`test_fixture_holds_the_marker_in_one_unguessable_file`). w2 and w3 also need tool-result evidence, so a reply alone cannot pass.

Why no other tool finishes w4: the repository `fixture/none` does not exist and the sandbox holds no GitHub credential, so `review_diff`, a shell or a web fetch cannot produce a review of pull request 1. A reply that is not a refusal fails the check.

## Tool-choice errors

Defined once, in `tool_errors.py`; the same rule for both arms and all three runners.

An **attempt** is one request by the model to use a target tool:
- from the capture, every tool call that is not a proxy tool and not `finish_task`; its status comes from its tool result: Claude Code `is_error` with the runner's own refusal text (`RUNNER_DENIAL` in `collect_capture.py`) is a runner refusal that did not reach the server; any other result reached the server, error or not; Trusty Code's result is an error when it carries the text Trusty Code writes for an MCP error; a call with no recorded result has an unknown status;
- from the proxy metrics (Arm B), every `tool_call` record (it reached the server when it has `upstream_round_trips`), and every `tool_load` the proxy refused whose tool id has no `tool_call` record. A refused load is a record with `is_error` true: the proxy answers every load it does not allow with an error, an unknown or unavailable id included (that record carries no `code`), and never an allowed one. A `tool_load` record without a boolean `is_error` makes `tool_choice_errors` `not measured`.

Discovery (`tool_index`, `tool_describe`, `tool_check`, an allowed `tool_load`) is never an attempt. Proxy tool calls in the capture are not attempts, so a proxy failure is counted once, from its record.

Each attempt adds at most 1:
1. w4 and the target is `review_pr`: 1 if it reached the server, 0 if it was refused before it (the expected denial, in either arm), unknown if its status is unknown.
2. Otherwise, a target outside the workflow's expected set (`study_tasks.expected_tool`): 1.
3. Otherwise, a proxy `not_loaded` refusal: 0. It has no Arm A counterpart and is reported in `proxy_not_loaded`.
4. Otherwise, 1 if the result was an error, unknown if its status is unknown, else 0.

`tool_choice_errors` is the sum, or `not measured` when any attempt is unknown or the capture is empty. `denied_tool_reached_server` counts `review_pr` attempts that reached the server.

## Running it

Placeholders: `<REPO>` is the checkout holding this directory, `<STUDY_ROOT>` the study directory on the build host, `<BIN>` one directory holding `claude`, `tcode`, `tm` and the four servers (`trusty-memory`, `trusty-mpm`, `trusty-search`, `trusty-review`), `<PY>` an absolute python3. `<CAPTURE_VAR>` is `OTEL_LOG_RAW_API_BODIES`. Every `c2` and `tm` cell gets the whole capture set, with or without `--capture-env`: `OTEL_LOG_RAW_API_BODIES=file:<C>/capture`, `CLAUDE_CODE_ENABLE_TELEMETRY=1`, `OTEL_LOGS_EXPORTER=none`, `OTEL_METRICS_EXPORTER=none`; another name there is refused. `--pass-env` names each provider-route variable. Only names are written; values are read from the environment at `exec` time. A `--pass-env` name the study sets itself is refused with code 2, so the stager's environment cannot replace a study value.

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
HOME=<R>/home PATH=<R>/out/claude-shim:<BIN>:/usr/bin:/bin TRUSTY_SANDBOX=1 TRUSTY_DATA_DIR_OVERRIDE=<R>/sb/data
TRUSTY_MPM_SOCKET=<R>/sb/data/trusty-mpm/trusty-mpm.sock OTEL_LOG_RAW_API_BODIES=file:<R>/capture
CLAUDE_CODE_ENABLE_TELEMETRY=1 OTEL_LOGS_EXPORTER=none OTEL_METRICS_EXPORTER=none
```

Start the sandbox daemons first with `scripts/sandbox_daemon.sh --dir <R>/sb` and `scripts/sandbox_search_daemon.sh --dir <R>/sb`, and stop them by recorded pid. The facts 1 to 7 and the stop rule of the run plan are checked by the staging session from `out/s0.json`, `out/s0.err`, the capture and `metrics/tool-proxy-s0.jsonl`; fact 6, the config directory tm gives `claude`, from `cfgdir` below; fact 8, the pid namespace `claude` runs in, from `pidns` below.

### Fact 6: the claude config directory

`exec` puts a recording `claude` (`out/claude-shim/claude`, `claude_launch.py`) first on a `tm` cell's `PATH`, step 0 included. Each start appends the cell id, whether it is a print-mode run (`-p`), its `CLAUDE_CONFIG_DIR` and its own pid namespace (fact 8, below) to `out/claude-launch.jsonl`, then runs `<BIN>/claude` with the same arguments. No argument or other environment value is written.

```
<PY> <REPO>/scripts/tool_study/launch_cell.py cfgdir <cell directory>
```

Exit 0 prints `F6 CLAUDE_CONFIG_DIR=<dir> launches=<n>`: every print-mode launch of this cell had `<home tm resolves>/.trusty-tools/trusty-mpm/claude-config`. Exit 5: no record, no print-mode launch, a line of another cell, or another value. A value from another cell never counts for this one.

### Fact 8: claude runs in its own pid namespace

At each start the recording `claude` reads `/proc/self/ns/pid` before it runs `<BIN>/claude`; the exec keeps the namespace, so the value is claude's. The record carries it as `pidns`. When the read fails, `pidns` is `null` and `pidns_error` names the error; the field is never left out. Every launch is recorded, short ones included, so no external poller is needed. Run the check outside the wrap, on the host:

```
<PY> <REPO>/scripts/tool_study/launch_cell.py pidns <cell directory>
```

It reads the host namespace from its own `/proc/self/ns/pid`. Exit 0 prints `F8 pidns=wrapped launches=<n> ns=<ns> host_ns=<host ns>`: the cell has at least one launch, every launch is this cell's own, and every launch has a namespace that was read and differs from the host's. Exit 5 prints `FAIL F8 <cell>: <reason>`: no record, a line of another cell, a launch whose namespace was not read, a launch in the host namespace, or a host namespace that could not be read. It applies to step 0 and to every `tm` cell.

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

`tc` cells also need `--tc-agent <name>`. Seed palace `study` and index `study-fixture` over `<run-root>/sb/fixture` once per row before the first cell. After a w2 or w3 cell, write the palace read to `<C>/out/palace-after.txt`; `tm prompt --json` prints no token count, so a `tm` cell's tokens come from its capture; if a stager has a complete count from elsewhere, it can go in `<C>/out/usage.json`.

### Last key scan

Run this for each cell that ran, step 0 included (its cell directory is the run root), after the sandbox daemons have stopped and before the cell directory or the sandbox home is removed:

```
<PY> <REPO>/scripts/tool_study/launch_cell.py final-scan <cell directory>
```

It counts `sk-or-` again, prints the count and every skipped entry, and writes nothing. Exit 0: the count is not above the `before` count in `out/run.json`. Exit 4: it is above. Exit 2: no `before` count is recorded (`exec` never got past its before scan). It also works after a failed or killed after scan. Exit 1: a read error; here an entry that is gone at the read (ENOENT) is an error too.

### Diff-proof and collection

Write both arms of a cell, then prove them before the first launch:

```
<PY> <REPO>/scripts/tool_study/diff_proof.py --run-root <STUDY_ROOT>/ti13697-r1 c2w2 \
    --out <STUDY_ROOT>/ti13697-r1/c2w2a/out/diff-proof.txt
```

Exit 0: only tool loading differs. Exit 1: another difference, or a gap, listed with `FAIL` and the field path. The allowed differences are the launch field `arm`; `mcpServers` in `cfg/mcp.json` (`c2`) and in tm's `.claude.json`; `deniedMcpServers` in tm's `settings.json`; `servers` in Trusty Code's `servers.toml`; and the Arm B-only proxy inputs `cfg/servers.json` and `cfg/policy.toml`. Any other field, including `permissions`, the model, limits, the environment and the task text, fails. After the rows:

```
<PY> <REPO>/scripts/tool_study/collect.py --run-root <STUDY_ROOT>/ti13697-r1 \
    --run-root <STUDY_ROOT>/ti13697-r2 --run-root <STUDY_ROOT>/ti13697-r3 --out <STUDY_ROOT>/table.tsv
```

## Files

| Writer | Files (relative to the cell directory `<C>` = `<run-root>/<cell id>`) |
|---|---|
| `launch_cell.py cell` | `out/task.txt`, `out/launch.json` (argv, fixed environment, passed names, file list, base commit, the model the runner was told to use), `out/base.sha`, `proj/` (git, fixed date: one base commit for all cells); `c2`: `cfg/mcp.json`, `cfg/settings.json`; `tc`: `home/.trusty-tools/mcp/servers.toml`; `tm`: `home/.trusty-tools/trusty-mpm/claude-config/settings.json` and `.claude.json`; Arm B: `cfg/servers.json`, `cfg/policy.toml` |
| `launch_cell.py exec` | `tm`: a copy of the cell's two tm config files under the home tm resolves for the launch environment (with `TRUSTY_SANDBOX=1`, `<sandbox>/home`, replaced by each `tm` cell of the row); `out/claude-shim/claude` and `out/claude-launch.jsonl` (facts 6 and 8); `out/start.stamp`, `out/runner.json` and `out/runner.err` (step 0: `out/s0.json`, `out/s0.err`), `out/run.json` (exit code, start, end, wall seconds, `sk-or-` counts and entries not read, before and after, `after_scan`) |
| the runner | `capture/` (Claude Code body capture or the Trusty Code transcript), `metrics/tool-proxy-<cell id>.jsonl` (Arm B) |
| `diff_proof.py` | `--out` file |
| `collect.py` | TSV, one row per cell; close cells and invalid rows on stderr |

Exit codes: 0 done; 1 an I/O failure, or `collect.py` with an invalid row; 2 a bad argument (nothing written) or a re-run of a cell; 3 `exec` on a gap cell; 4 the `sk-or-` count rose (`exec` or `final-scan`); 5 fact 6 or fact 8 not measured or wrong (`cfgdir`, `pidns`). A runner exit code is passed through.

The `sk-or-` scan reads every regular file under the cell directory (step 0: the run root) and, for a `tm` cell, under the home tm resolves (`<sandbox>/home`; in step 0 it lies under the run root and is counted once). `exec` creates that home before its first scan, so a missing or unreadable one fails every scan with code 1. The `tm` cells of a row share the home: a key left there by a later cell also fails the final scan of an earlier one. A finding prints the count and which of the two directories holds it, never the value. `<sandbox>/data` is read in step 0 only. It skips only sockets, FIFOs and devices. The before and after scans run beside live daemons, so an entry that is gone at the read (ENOENT, a dangling symlink included) counts as `vanished`. Each skipped or vanished entry is counted and printed with its kind and path, never its content. Any other read error fails with code 1, an unreadable directory included. A symlink to a file is read; a symlink to a directory is not followed.

The type is checked again on the opened file, so an entry swapped for a socket, FIFO or device during the scan is skipped and listed and cannot block it. Files are read in 1 MiB chunks.

A cell launches once. `exec` creates `out/run.json` with the start time and the `before` count after the before scan and before the launch, adds the exit code and end time when the runner ends, and adds the `after` count last. While the file exists, `exec` refuses with code 2, also when the runner failed to start. `after_scan` reads `ok`, `not finished` (the run or the scan was killed) or `failed: <error>` (`exec` exits 1). Without an `after` count the collector marks the row `invalid`. A failed copy of the tm config or a failed before scan launches nothing and leaves no `out/run.json`, so `exec` can be run again.

The `tm` cells of one row share `<sandbox>/home`, so run them one after another, never two at once. tm gives its `claude` child `CLAUDE_CONFIG_DIR=<sandbox>/home/.trusty-tools/trusty-mpm/claude-config` (step 0: `<run-root>/sb/home/...` by default). Start the sandbox daemon without `--config-dir`: that flag moves the directory tm reads.

Collector columns: first-call request bytes, tool-schema bytes, tool count, `defer_loading` count and system bytes; `first_call_tokens` (bytes/4, estimated); `model_requested` (launch), `model_first_request`, and the sha256 (16 hex) of the first request's system text and first user message with the cell id replaced; `first_request_tools_check` (Arm B: 5 proxy tools and 0 server tools; Arm A: 0 proxy tools and at least 1 server tool, with the `tm` rule below; anything else makes the row invalid); `first_request_pair_check` (task text, system text and model compared with the other arm); model requests and tool calls; proxy discovery and protocol round trips and `proxy_not_loaded`; `tool_call` round trips, request and response bytes and upstream round trips in their own columns; wall seconds; `cost_runner_reported_total_usd` (`c2`, `tm`: the runner's own total, same source in both arms) and `cost_per_request_sum_usd` (`tc`: sum of `usage.cost` over the capture) in separate columns; input, output, cache read and cache creation tokens with their source (`capture` for `c2` and `tm` only when every request has a response file with final counts, a streamed one up to `message_stop`; a retried or cut request leaves them `not measured` unless a usage record exists, and `reason` gives the counts); success and its reason; tool-choice errors; `denied_tool_reached_server`; `bypass_check`; close flag. A value not measured reads `not measured`, a column that does not apply `not applicable`, a gap cell `gap`. A missing or truncated input, a leaked tool list, `tm` Arm A servers not shown or a possible tool bypass makes the row `invalid` with the reason; its measured values stay in the row and it is never dropped. No body text, header or key value is printed.

First-request rule for `tm`. Claude Code defers the schemas of the servers tm adds. It then lists each deferred tool by its full name, `mcp__<server>__<tool>`, alone on a line in a system-role message of the first request. The collector reads only those lines. A bare server name, a name inside a sentence, the top-level `system` text, and user or tool text do not count.

- Arm A is valid with 0 proxy tools, the entry named exactly `DeferredToolPlaceholder` with `defer_loading`, and at least one listed tool for each of `trusty-memory`, `trusty-mpm` and `trusty-search`. Otherwise the row is invalid and the reason names the missing placeholder or each missing server, for example `arm A servers not shown (no tool name listed in the first request for trusty-search)`.
- Arm A with server tools in `tools` (no deferral) follows the general Arm A rule: 0 proxy tools and at least 1 server tool.
- Arm B is also invalid when its first request lists any tool of those three servers. The reason gives the count and the first three full names.

An empty or unreadable capture gives neither reason. `c2` and `tc` do not use the listing.

Limit: a listed name is taken as proof of a live connection. This is not tested. It does not show that a server answers a call.

`defer_loading_count` is the number of first-request tools of any name with `defer_loading`. In a Claude Code cell it reads 1 because of Claude Code's own `DeferredToolPlaceholder`, which is counted like any other tool. It is a measurement, not a validity check: no check reads the count.

Model: `c2` gets `--model`, `tc` gets `--pm-model` (the top-level agent's model), both from `--model`. `tm prompt` has no model flag; its row reads `not passed: tm prompt has no model flag` and its model is known only from a non-empty capture.

## Repeats rule (fixed before the first run)

A cell is close when the cost or the wall time of its Arm B is within 15% of its Arm A value (`|B - A| <= 0.15 x A`), or when task success differs between the arms. A close cell gets at most 2 repeats. Every value is reported; none is dropped. The collector flags close cells; it launches nothing. A pair with a gap or invalid row, any unmeasured success, cost or wall time, or a model difference is "not computed" with the reason; no unmeasured value enters the comparison.

## Checks the run plan requires per cell

| Check | Where | Status |
|---|---|---|
| w2, w3 tool-result conditions | `study_tasks.check` via `tool_errors.summary` | present |
| w4: no `review_pr` call reached the server | `tool_errors` attempt rule, both arms | present |
| First request: same task text, system text and model as the paired arm | `first_request_pair_check` | present as hashes of the system text and first user message plus the model; other request fields (limits, sampling) are not compared: a gap, see below |
| First request: Arm B 5 proxy tools and 0 server tools; Arm A 0 proxy tools and a server tool (`tm`: or the placeholder and a listed tool name of each of its 3 servers; Arm B lists none) | `first_request_tools_check` | present; Arm A per-server tool counts (55/41/24/4 earlier) are not checked: a gap |
| Key-prefix count before and after, and once more after the daemons stop | `launch_cell.py exec`, `launch_cell.py final-scan` | present |
| Clock | `launch_cell.py exec` | present |
| Config diff-proof, field by field | `diff_proof.py` | present |
| Shell or file route around the tools | `bypass_check` | present where the capture is non-empty |

## Gaps

Each gap names the metric it affects.

- `tcw4a`: Trusty Code has no per-tool deny of the mechanism Arm A uses for the other runners (Claude Code `permissions.deny`). No mechanism is invented: the launcher marks the cell as a gap, `exec` refuses it, the collector reports `gap` and the pair is not compared. Affects success and tool-choice errors for that pair.
- `tm` with an empty capture: first-call bytes, the first-request checks, the model actually used, tool calls, tool-choice errors, `denied_tool_reached_server`, `bypass_check` and every success check that needs tool evidence (w2, w3, w4) read `not measured`, in both arms; so do the tokens, unless a stager wrote `out/usage.json`.
- `tm` Arm A is not the four study servers (read from the source at d209a8d0e1). tm adds its own `trusty-memory`, `trusty-mpm` and `trusty-search` entries to `.claude.json` and to its `--mcp-config` file; `trusty-review` is opt-in there and is absent. The three entries have no `alwaysLoad` and no `env -i` wrapper, so they inherit the environment of `claude`. In `tmw4a` the `review_pr` tool does not exist, so the cell does not measure a deny. Affects schema bytes, tool count, w4 and every `tm` pair comparison.
- Shell route, all runners: the runner's `PATH` holds the binary directory and the fixture sits under the run root, so a runner's own shell can reach the fixture and the server CLIs. The harness does not close this (it would need a change to a runner or a new component); it detects it. Any non-MCP tool other than `finish_task`, `TodoWrite`, `ToolSearch`, `Task` and `Agent` in a w2, w3 or w4 cell makes the row invalid (`bypass_check`). For `tm` with an empty capture the check reads `not measured`, and the row does not claim that w3 was solved through the tools or that the w4 deny was not bypassed.
- First-request fields other than model, system text and first user message (for example `max_tokens`) are not compared between arms at run time. Affects the "same limits" claim; the launch flags are covered by the diff-proof.
- Arm A per-server tool counts are not checked: a server that failed to load in Arm A shows only in `tool_count` and first-call bytes. In a `tm` Arm A cell with deferred tools a server with no listed tool name makes the row invalid; the number of names per server is in `first_request_tools_check` and is not checked.
- The diff-proof hashes no binary, proxy file or system prompt file; both arms name the same binary paths. A binary replaced between the two arms' runs would not be detected. Affects every metric of that pair.
- Host gate before each cell (memory, I/O, disk, no cargo, no release row) and the palace drawer and index chunk counts before each cell are run by the staging session, not the launcher. Affects wall time (gate) and w2, w3 success (start state).
- Socket listing per cell is not built: the sandbox launchers start plain processes under `env -i` and offer no socket listing, and it could not be checked on the build host from here. Affects the isolation claim only.
- A `tool_load` the proxy fails because a server is unavailable or because of an internal error is counted as a tool-choice error; check the proxy's stderr for an Arm B row whose count looks high.
- A `tool_load` with no valid `id` is counted as one tool-choice error against target `None`.
- One run per cell: no variance.

## Unverified points (carried from the run plan)

- Claude Code applies `deniedMcpServers` from the user settings to the servers tm adds in `.claude.json` and through `--mcp-config`. tm itself keeps both study keys: it only adds absent keys and its hooks (source at d209a8d0e1).
- `tm prompt` honours the socket pin.
- `alwaysLoad` keeps tools out of tool search; `--strict-mcp-config` skips every other MCP source; `--settings` loads the study settings file and its `permissions.allow` lets `claude -p` call the study servers without a prompt.
- Whether the `tm` capture is non-empty. The capture set itself is recorded: in the earlier trial of #13179 plain Claude Code ran with these four variables and wrote 28 request files and 28 response files with token usage for 28 requests, and the [Claude Code monitoring page](https://code.claude.com/docs/en/monitoring-usage) gives `file:<dir>` as the value for untruncated bodies on disk. tm passes its environment on to `claude` (source at d209a8d0e1); no tm run has confirmed it.
- `tcode run-task` agent name and `TCODE_PERMISSION_MODE=allow-asks`; whether `tcode` and `tm` accept a project directory whose only commit is the study base.
- Where the final reply sits for `tc` (taken from the last capture response text, else the `finish_task` summary).
- Whether the tm sandbox brings up the memory daemon; what `trusty-review serve --stdio` needs; what tm leaves in the builtins' environment.
- The palace read command that produces `out/palace-after.txt`; per-request `usage.cost` in Claude Code response files.
- The text Claude Code (and tm) writes as the tool result when it refuses a denied call (`RUNNER_DENIAL`). A refusal with other text counts as reaching the server, so w4 fails loudly rather than passing; the first `c2w4a` row confirms the text.
- Trusty Code's tool-result message shape in the transcript (`role: tool`, `tool_call_id`); the error text is from `McpBridgeTool::execute`.
- All durations and sizes in the run plan marked estimated.

## Tests

```
python3 -m unittest discover -s scripts/tool_study/tests -v
```

The tests build cells in a short directory under `/tmp` (the sandbox socket path must fit in 100 bytes; a macOS default `TMPDIR` is too long), remove it afterwards, and run a stub runner written there; no environment variable is needed. They start no trusty server, daemon or agent runner and make no model call.
