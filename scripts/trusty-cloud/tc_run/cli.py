"""`tc-run` verbs: start, watch, send, cancel, stop, follow-up, finalize, status, teardown, cleanup (#14140).

Why: an operator drives one trusty-cloud session from the Mac with one
command; every verb but `start` is a short process that reads the run dir
or asks the run's agent over `ctl.sock`.
What: `main(argv)` parses and dispatches. `start` writes `run.json`, spawns
the detached agent (`tc-run _agent <run-dir>`, `python3 -I`), waits until the
session is attached (exit 1 when the run fails before that), and prints the run id. `finalize` and `teardown` go through the
agent while it lives and run in-process when it is gone. `cancel` is
`session.cancel` only (the session takes a follow-up); `stop` ends the run
(`stops.end_run`: cancel, keep the patch, remove every container, end the
tunnel). Task and follow-up text can come from a file (`--task-file`,
`--text-file`), so no shell quoting touches it. `--model fake-upstream` is
a rehearsal against `signer/fake_bedrock.py`: `start` reads the signer's
last `start` line and refuses a fake upstream for `live` and the real
Bedrock for `fake-upstream`; such a run is never accepted. `cleanup <id>`
or `cleanup --all` removes whatever carries the run label and records it.
#14140: `--deadline-min` is at most 30 for every run; a link run takes its
signer port from the signer log and refuses a signer another live run uses;
`start --node evo` refuses with no pinned node host key (`$TC_KNOWN_HOSTS`).
#14140: a mock `start` refuses an unknown mode, then checks the node's tcode
build (`guard.check_node`) before the agent starts, so a stale binary starts
no session. `send --after-event KIND[:TOOL]` waits in `events.jsonl` for that
event (e.g. the coder's `tool_started:bash`) before it sends.
#14197: `start --template <folder>` takes options and the PM's instructions from a session template (`template`).
Test: `tests.test_flow`, `tests.test_nodes.CliTest`, `tests.test_concurrent`, `tests.test_mock_guard`.
"""
# #14140: command line.

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

from . import completion, ctl, guard, metrics, ops, records, recovery, stops, template
from .args import DEFAULT_SIGNER_PORT, MAX_DEADLINE_MIN, parser as _parser, resolve
from .nodes import EvoNode, LINK_MODELS, NodeError, check_evo_start, make_node
from .rundir import RunDir, new_run_id, now_iso, pid_alive, runs_root
from .signers import identify, last_start, other_signers

TC_RUN = Path(__file__).resolve().parent.parent / "tc-run"


class UsageError(Exception):
    """A request the driver refuses before touching anything."""


def read_text(text: str | None, path: str | None, what: str) -> str:
    """The text given inline or in a file; a file loses its trailing newlines only."""
    if (text is None) == (path is None):
        raise UsageError(f"give the {what} inline or with a file, not both or neither")
    if path is not None:
        text = Path(path).read_text(encoding="utf-8").rstrip("\n")
    if not text or not text.strip():
        raise UsageError(f"the {what} is empty")
    return text


def new_state(args: argparse.Namespace, run_id: str, chosen: template.Template | None = None) -> dict[str, Any]:
    """The initial `run.json` of a run, from the `chosen` session template when there is one."""
    sources, signer = resolve(args, chosen.values if chosen else {}), None
    if args.model in LINK_MODELS and not args.signer_url:
        raise UsageError(f"--model {args.model} needs --signer-url")
    if args.node == "evo" and not args.image:
        raise UsageError("--node evo needs --image (or $TC_IMAGE), e.g. trusty-cloud-node:<sha12>")
    if args.node == "evo":
        try:
            check_evo_start(args.test_image)                    # #14140: no test image, host key or host, no run
        except NodeError as exc:
            raise UsageError(str(exc)) from None
    if args.node == "evo" and args.model in LINK_MODELS:
        if not args.fwd_image:
            raise UsageError("live on the node needs --fwd-image (the forwarder sidecar, python3 3.11+)")
        if not args.signer_log:
            raise UsageError("live on the node needs --signer-log, so the driver stops the run when the signer stops")
    if args.model == "mock":
        try:
            guard.check_mode(args.mock_mode)                    # #14140: a mode no tcode has builds a live client
        except guard.GuardError as exc:
            raise UsageError(str(exc)) from None
    if args.fwd_idle_s <= 0:
        raise UsageError("--fwd-idle-s must be above 0")
    if not 0 < args.deadline_min <= MAX_DEADLINE_MIN:          # #14140: every run, as the signer refuses
        raise UsageError(f"--deadline-min must be above 0 and at most {MAX_DEADLINE_MIN:g}")
    if not 0 <= args.follow_up_wait_s <= completion.MAX_WAIT_S:
        raise UsageError(f"--follow-up-wait-s must be at least 0 and at most {completion.MAX_WAIT_S:g}")
    if not 1 <= args.pm_max_turns < 2**32:                      # #14192: tcode reads a u32 and refuses 0
        raise UsageError("--pm-max-turns must be at least 1 and below 2^32")
    signer_port = args.signer_port or DEFAULT_SIGNER_PORT
    if args.model in LINK_MODELS and args.signer_log:
        signer = check_signer_upstream(args.signer_log, fake=args.model == "fake-upstream")
        logged = signer.get("port")
        if logged is not None:                                  # #14140: each run's own signer, on its own port
            if args.signer_port is not None and args.signer_port != logged:
                raise UsageError(f"--signer-port {args.signer_port} is not the port in the signer log ({logged})")
            signer_port = logged
    if chosen:
        template.check_budget(args, signer)
    args.task = read_text(args.task, args.task_file, "task")
    model_id = args.model_id
    pm_model = model_id if model_id.startswith("bedrock/") else f"bedrock/{model_id}"
    state: dict[str, Any] = {
        "run_id": run_id, "repo": args.repo, "sha": args.sha, "task": args.task, "test": args.test,
        "node": args.node, "image": args.image, "test_image": args.test_image,
        "model": args.model, "model_id": model_id, "pm_model": pm_model, "mock_mode": args.mock_mode,
        "upstream": {"live": "bedrock", "fake-upstream": "fake"}.get(args.model, "none"),  # #14140
        "signer_url": args.signer_url, "signer_port": signer_port,
        "signer_log": os.path.abspath(args.signer_log) if args.signer_log else None,
        "fwd_image": args.fwd_image, "fwd_idle_s": args.fwd_idle_s, "region": args.region, "cpus": args.cpus, "memory": args.memory,
        "deadline_s": int(args.deadline_min * 60), "budget_usd": args.budget_usd,
        "pm_max_turns": args.pm_max_turns, "follow_up_wait_s": args.follow_up_wait_s,
        "container": f"tc-{run_id}", "session_id": None, "accepted": None,
        "times": {"started": now_iso(), "checkout_done": None, "ended": None},
        "tasks": [], "node_status": "provisioning", "node_error": None, "stats": {"samples": 0},
        "patch": None, "copy": None, "copy_error": None, "test_run": None, "teardown": None, "finalized_at": None, "agent_pid": None,
        "records": {"format": records.FORMAT, "state": "open"},     # #14192: only the agent's last save says complete
    }
    if chosen:
        state.update(template=chosen.record(sources), signer_checked=stops.signer_id(signer) if signer else None)
    node = make_node(state, RunDir(Path("/nonexistent")))  # AwsNode raises here
    state.update(node_provider=node.provider, node_instance_type=node.instance_type, node_region=node.region)
    return state


def check_signer_upstream(path: str, fake: bool) -> dict[str, Any]:
    """#14140: the signer's last `start` line must name the upstream this run needs; a live Ergo run never
    goes to a fake, and a rehearsal never goes to the real Bedrock."""
    start = last_start(path)
    if not start:
        raise UsageError(f"no signer start line in {path}: start the signer first")
    if start.get("upstream_fake") is not fake:
        if fake:
            raise UsageError("--model fake-upstream needs a signer started with --upstream (a loopback fake), "
                             "but this signer forwards to the real Bedrock")
        raise UsageError("--model live refuses a signer on a fake upstream (upstream_fake is not false); "
                         "a fake upstream is a rehearsal only")
    return start


def check_signer_free(state: dict[str, Any]) -> None:
    """#14140: one signer (one spend ledger, one port) per run; refuse a signer another live run uses.
    #14192: a paid run also needs every other signer on this host gone, whatever run directory it served."""
    if state["model"] not in LINK_MODELS:
        return
    others = other_signers(state["signer_log"]) if state["model"] == "live" else {}
    if others:
        raise UsageError(f"no paid start while another signer lives on this host: {'; '.join(others.values())}. "
                         f"Check it with: ps -ww -o pid,command -p {','.join(map(str, others))}")
    for path in sorted(runs_root().glob("*/run.json")):
        if path.parent.name == state["run_id"]:
            continue
        try:
            other = json.loads(path.read_text())
        except (OSError, ValueError):
            continue
        mine, its = state.get("signer_process") or {}, other.get("signer_process") or {}
        if mine.get("started") and (mine["pid"], mine["started"]) == (its.get("pid"), its.get("started")):
            raise UsageError(f"the signer (pid {mine['pid']}) belongs to run {other.get('run_id')}, whose verbs end it: "
                             "start one signer per run")        # #14626
        live = not other.get("stop") and not other.get("teardown") and \
            (other.get("agent_pid") is None or pid_alive(other.get("agent_pid")))
        if live and other.get("model") in LINK_MODELS and (
                (state["signer_log"] and other.get("signer_log") == state["signer_log"])
                or other.get("signer_port") == state["signer_port"]):
            raise UsageError(f"the signer (log {state['signer_log']}, port {state['signer_port']}) is in use by run "
                             f"{other.get('run_id')}: start one signer per run, each with its own --log and --port 0")


def claim_run_dir() -> tuple[str, RunDir]:
    """#14140: a new run id whose directory this process made; two concurrent starts never share one."""
    for _ in range(8):
        run_id = new_run_id()
        rd = RunDir.for_id(run_id)
        try:
            rd.create()
        except FileExistsError:
            continue
        return run_id, rd
    raise UsageError("no free run id after 8 tries")


def register(args: argparse.Namespace) -> tuple[str, RunDir, dict[str, Any]]:
    """Why: `start` without the agent, so four concurrent starts can be checked offline (#14140).
    What: claim a run dir, build and save `run.json`; a refusal removes the dir it made.
    Test: `tests.test_concurrent.ConcurrentRunsTest`.
    """
    if args.node == "local" and args.model in LINK_MODELS:      # #14192: no link there that a stop could cut
        raise UsageError(f"--node local runs mock models only; --model {args.model} needs --node evo")
    chosen = None if args.template is None else template.load(args.template)
    run_id, rd = claim_run_dir()
    try:
        state = new_state(args, run_id, chosen)
        if chosen:
            chosen.save(rd)
        if state["model"] in LINK_MODELS and state["signer_log"]:
            state["signer_process"] = identify(state)           # #14626: the one process this run may end
        rd.save(state)
        check_signer_free(state)        # after the save, so two starts at once see each other (both refuse)
        if why := (state.get("signer_process") or {}).get("why"):
            raise UsageError("no start: tc-run could never end the signer, as it cannot record which process it is "
                             f"({why}); start again, with a new signer if this one has ended")      # #14626
    except BaseException:
        shutil.rmtree(rd.path, ignore_errors=True)
        raise
    return run_id, rd, state


def check_tcode(state: dict[str, Any], rd: RunDir) -> str | None:
    """#14140: a mock run's tcode build check, before the agent; the refusal, or `None` when it passed."""
    if state["model"] != "mock":
        return None
    try:
        state["tcode_version"] = guard.check_node(make_node(state, rd), state["mock_mode"])
        rd.save(state)
        return None
    except (guard.GuardError, NodeError, OSError, subprocess.TimeoutExpired) as exc:
        reason = f"tcode check: {exc}"
    state.update(node_status="failed", node_error=reason)
    state["times"]["ended"] = now_iso()
    rd.save(state)
    return reason


def cmd_start(args: argparse.Namespace) -> int:
    args.run_id, rd, state = register(args)
    run_id = args.run_id
    refused = check_tcode(state, rd)
    if refused:
        print(run_id)
        print(f"tc-run: start refused: {refused}", file=sys.stderr)
        return 1
    with open(rd.agent_log, "ab") as log:
        agent = subprocess.Popen([sys.executable, "-I", str(TC_RUN), "_agent", str(rd.path)],
                                 stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True,
                                 close_fds=True)
    deadline = time.monotonic() + args.wait_s
    while time.monotonic() < deadline:
        time.sleep(0.2)
        ended = agent.poll() is not None        # #14192: read before run.json, which then has its last word
        cur = rd.load()
        stop = cur.get("stop")
        if cur.get("boot_done") and cur.get("node_status") != "failed" and (stop or {}).get("by") in (None, "completion"):
            print(run_id)
            return 0
        if ended or stop or cur.get("node_status") == "failed":     # also when the session has started
            print(run_id)
            why = "a verb ended it first" if (rd.path / records.NO_START).exists() else \
                f"stopped by {stop['by']}" if stop else "the agent ended; see agent.log"
            print(f"tc-run: start failed: {cur.get('node_error') or why}", file=sys.stderr)
            return 1
    print(run_id)
    print(f"tc-run: no session after {args.wait_s:.0f}s; see {rd.agent_log}", file=sys.stderr)
    return 1


def _line(env: dict[str, Any]) -> str:
    ev = {k: v for k, v in (env.get("event") or {}).items() if k not in ("session_id", "type")}
    return f"{env.get('seq')} {env.get('at')} {env.get('kind')} {json.dumps(ev, sort_keys=True)}"


def cmd_watch(args: argparse.Namespace) -> int:
    rd = _existing(args.run_id)
    seq = args.after_seq
    while True:
        for env in rd.read_events(seq):
            print(json.dumps(env, sort_keys=True) if args.json else _line(env), flush=True)
            seq = int(env["seq"])
        state, _ = records.load(rd)             # #14192: a dead agent's running task is marked here
        if not args.follow:
            return 0
        tasks = state.get("tasks") or []
        done = tasks and not any(t["status"] == "running" for t in tasks)
        if (done or not pid_alive(state.get("agent_pid"))) and not rd.read_events(seq):
            return 0
        time.sleep(0.5)


def _existing(run_id: str) -> RunDir:
    rd = RunDir.for_id(run_id)
    if not rd.exists():
        raise UsageError(f"no run {run_id} under {rd.path.parent}")
    return rd


def _ask(rd: RunDir, op: str, **fields: Any) -> dict[str, Any]:
    if not ctl.reachable(rd.ctl_sock):
        raise UsageError(f"the run's agent is not running (see {rd.agent_log})")
    answer = ctl.request(rd.ctl_sock, op, **fields)
    if not answer.get("ok"):
        raise UsageError(answer.get("error", "the agent refused"))
    return answer


def wait_event(rd: RunDir, spec: str, wait_s: float) -> dict[str, Any]:
    """Why: a steer must reach the PM after the coder's bash starts, not on a timer (#14140).
    What: the first envelope in `events.jsonl` whose `kind` is KIND (and `event.tool` TOOL, when given);
    `UsageError` when the run's tasks end, its agent is gone, or `wait_s` passes first.
    Test: `tests.test_flow.FlowTest.test_send_after_event_waits_for_the_coders_bash`,
    `tests.test_flow.FlowTest.test_send_after_event_refuses_when_the_task_ends_without_it`.
    """
    kind, _, tool = spec.partition(":")
    limit = time.monotonic() + wait_s
    while True:
        state = rd.load()                       # before the events, so an ended run's last events are read
        for env in rd.read_events():
            if env.get("kind") == kind and (not tool or (env.get("event") or {}).get("tool") == tool):
                return env
        tasks = state.get("tasks") or []
        if (tasks and not any(t["status"] == "running" for t in tasks)) or not pid_alive(state.get("agent_pid")):
            raise UsageError(f"no {spec} event: the run's task ended first; nothing sent")
        if time.monotonic() >= limit:
            raise UsageError(f"no {spec} event after {wait_s:.0f}s; nothing sent")
        time.sleep(0.2)


def cmd_send(args: argparse.Namespace) -> int:
    rd = _existing(args.run_id)
    text = read_text(args.text, args.text_file, "text")
    if args.after_event:
        wait_event(rd, args.after_event, args.wait_s)
    result = _ask(rd, "send", text=text)["result"]
    print(f"queued:{json.dumps(bool(result.get('queued')))}")
    return 0


def cmd_cancel(args: argparse.Namespace) -> int:
    result = _ask(_existing(args.run_id), "cancel")["result"]
    print(f"status:{result.get('status')}")
    return 0


def cmd_stop(args: argparse.Namespace) -> int:
    """End the run and wait for its agent's end. With no live agent, remove what carries the run's name in-process."""
    rd, record = _existing(args.run_id), None
    up = _agent_up(rd)
    if up:
        record = _ask(rd, "stop")["result"]
        for error in record.get("errors") or []:            # e.g. the agent could not save run.json
            print(f"tc-run: {error}", file=sys.stderr)
    if not _wait_agent_gone(rd, cut=True, asked=up):
        return 1
    state, _ = records.load(rd)
    if not state.get("stop"):
        if record:                                          # #14192: only the agent's answer has it
            state["stop"] = record
            ops.record_cleanup(state, record["cleanup"], "stop")
            recovery.settle(state, rd)
        else:
            node = make_node(state, rd)
            cleanup, _, _, _ = ops.end_without_agent(state, node, "stop", node.remove, node.leftovers)
            state["node_status"] = "decommissioning" if cleanup != "unproven" else "failed"
            if cleanup == "unproven":                       # #14140: as end_run, metrics.json schema 1
                state["teardown"] = {"result": "failed", "leftover": None, "at": state["stop"]["at"]}
            recovery.settle(state, rd, "its agent was gone")
        rd.save(state)
        metrics.write(rd, state, rd.read_events(), ops.load_transcript(rd))
    lost = (state.get("cleanup") or {}).get("result") != "clean" and ops.end_tunnel(state)
    record, left = state["stop"], (state.get("cleanup") or {}).get("detail") or lost
    empty = record.get("patch_saved") and (state.get("patch") or {}).get("bytes") == 0
    print(f"stopped:{record['by']} patch_saved:{json.dumps(bool(record.get('patch_saved')))}{' (no changes)' if empty else ''} "
          f"cleanup:{'unproven' if lost else record.get('cleanup')}" + (f": {left}" if left else ""))
    return 1 if lost else 0


def cmd_follow_up(args: argparse.Namespace) -> int:
    text = read_text(args.text, args.text_file, "text")
    result = _ask(_existing(args.run_id), "follow_up", text=text)["result"]
    print(f"session_id:{result.get('session_id')} status:{result.get('status')}")
    return 0


def cmd_finalize(args: argparse.Namespace) -> int:
    rd = _existing(args.run_id)
    if not rd.load().get("stop") and ctl.reachable(rd.ctl_sock):
        print(_ask(rd, "finalize")["message"])
        return _no_patch(rd.load())                         # the agent saved it before it answered
    if not _wait_agent_gone(rd):                            # #14192: it still writes run.json
        return 1
    state, _ = records.load(rd)
    msg = ops.finalize(state, rd, make_node(state, rd), None)
    rd.save(state)
    print(msg)
    if ops.untested(state):                                 # #14187: e.g. the node does not answer; a later try can
        print(f"tc-run: the test step gave no exit code: {msg.partition('test exit unknown: ')[2]}", file=sys.stderr)
        return 1
    return _no_patch(state)


def _no_patch(state: dict[str, Any]) -> int:
    """#14479: the exit code of a `finalize`: 1, and why, when it could not read the patch."""
    if (state.get("patch") or {}).get("bytes") is not None:
        return 0
    print(f"tc-run: no patch was read: {(state.get('patch') or {}).get('error')}", file=sys.stderr)
    return 1


def _patch_held(rd: RunDir) -> str | None:
    """#14187: why a finished run does not end. From its agent, as run.json cannot be written on a full disk."""
    try:
        return ctl.request(rd.ctl_sock, "ping", timeout=5).get("patch_held") if rd.ctl_sock.exists() else None
    except (OSError, ValueError):
        return None                             # no agent


def cmd_status(args: argparse.Namespace) -> int:
    rd = _existing(args.run_id)
    lives = records.agent_lives(rd)             # before the load: an agent that is ending can still change the result
    state, _ = records.load(rd)
    held = None if not lives or state.get("stop") or metrics.work_status(state) == "running" else _patch_held(rd)
    doc = metrics.build(state, rd.read_events(), ops.load_transcript(rd))
    print(f"run.work_status={doc['run']['work_status']}")
    print(f"records={metrics.records_state(state)}")
    ended_as = (state.get("tasks") or [{}])[-1].get("ended_as")
    if ended_as not in (None, "finished"):                      # #14192: e.g. turn_cap_exceeded, not just "failed"
        print(f"task.ended_as={ended_as}")
    print(f"node.status={doc['run']['node']['status']}")
    print(f"cost.known_usd={doc['cost']['known_usd']}")
    if state.get("node_error"):
        print(f"node.error={state['node_error']}")
    if state.get("stop"):
        print(f"stop.by={state['stop']['by']}")
        print(f"stop.reason={state['stop']['reason']}")
        for error in state["stop"].get("errors") or []:
            print(f"stop.error={error}")
    print(f"upstream={state.get('upstream') or 'unknown'}{' (rehearsal: never acceptance)' if doc['run']['accepted'] is False and state.get('upstream') == 'fake' else ''}")
    cleanup = (state.get("cleanup") or {}).get("result") or "unknown"
    if held:
        print(f"patch={held}")
        cleanup = "not started (the patch is not saved)"
    print(f"cleanup={'ending (the agent has not ended yet)' if lives and cleanup == 'clean' else cleanup}")
    return 0


def _agent_up(rd: RunDir) -> bool:
    """#14479: whether the agent takes requests, after up to 30 s: it has its lock before its socket, and a stop in between
    was lost. An agent that is gone ends the wait, and one that has not started never will.
    Test: `tests.test_stop_paths.NotGoneTest.test_a_stop_between_the_agents_lock_and_its_socket_is_not_lost`.
    """
    limit = time.monotonic() + 30
    while not (up := ctl.reachable(rd.ctl_sock)) and time.monotonic() < limit and not records.agent_gone(rd, rd.load()):
        time.sleep(0.2)
    return up


def _wait_agent_gone(rd: RunDir, cut: bool = False, asked: bool = True) -> bool:
    """Up to 30 s for an agent that is ending; whether it is gone. One that has not started never will.

    When it lives on, the verb must not write run.json, as the agent does; `cut` ends its tunnel. Without `asked`,
    `_agent_up` has waited already.
    """
    limit = time.monotonic() + (30 if asked else 0)
    while not records.agent_gone(rd, rd.load()):
        if time.monotonic() >= limit:
            lost = cut and ops.end_tunnel(rd.load())
            print("unproven: the run's agent has not ended after 30 s and may start or keep things; try again" + (f"; {lost}" if lost else ""))
            return False
        time.sleep(0.2)
    return True


def cmd_teardown(args: argparse.Namespace) -> int:
    rd = _existing(args.run_id)
    up = _agent_up(rd)
    if up:
        ctl.request(rd.ctl_sock, "shutdown")
    if not _wait_agent_gone(rd, cut=True, asked=up):
        return 1
    state, _ = records.load(rd)
    msg = ops.teardown(state, rd, make_node(state, rd))
    rd.save(state)
    print(f"teardown:{msg}")
    return 0 if msg.startswith("clean") else 1


def _end_live(rd: RunDir) -> bool:
    """#14192: a live run ends through its agent's one stop before a cleanup takes its containers away.

    A stop that fails is reported and the removal goes on: the containers must go in any case.
    """
    up = _agent_up(rd)
    try:
        if up:
            _ask(rd, "stop")
    except (UsageError, OSError, ValueError) as exc:
        print(f"tc-run: {rd.path.name}: the agent did not stop: {exc}", file=sys.stderr)
    return _wait_agent_gone(rd, cut=True, asked=up)


def cmd_cleanup(args: argparse.Namespace) -> int:
    """#14140: remove by the run label; prove it with a second listing; record it in each run it settles."""
    runs: list[RunDir] = []
    gone, lost, failed = True, None, False      # every agent; why a tunnel may still live; work was lost
    if args.all:
        known = set()                   # runs whose lost work a verb has reported already
        node = EvoNode({"run_id": "all", "node": "evo", "model": "mock"}, RunDir(Path("/nonexistent")))
        runs = [RunDir(p) for p in sorted(runs_root().glob("*")) if (p / "run.json").exists()]
        found, runs = runs, [rd for rd in runs if records.each([rd], lambda rd: bool(rd.load()["run_id"]))]

        def stop(rd: RunDir) -> bool:
            nonlocal gone, lost
            state = rd.load()
            if state.get("work"):
                known.add(rd.path.name)
            if state.get("node") == "evo":
                others, gone = gone, False                      # until this one is proven gone too
                mine = _end_live(rd)
                lost = ops.end_tunnel(state) or lost
                gone = mine and others
            return True

        good = records.each(runs, stop) and len(runs) == len(found)     # #14626: one bad run keeps no other from its end
        result, removed, left, detail = ops.cleanup(None, None, node, None)
        if result == "clean" and gone and not lost:             # nothing of any run is left on the node
            good = records.each(runs, records.settle) and good
        good = records.end_signers(runs, args.verb) and good    # #14626: last, as in every other end of a run
        failed = not (records.each([rd for rd in runs if rd.path.name not in known], records.tell_work) and good)
    else:
        rd = RunDir.for_id(args.run_id)
        if rd.exists():
            gone = _end_live(rd)
            state, _ = records.load(rd)
            result, removed, left, detail = ops.cleanup(state if gone else None, rd, make_node(state, rd), args.run_id)
            if gone:
                rd.save(state)
        else:
            node = EvoNode({"run_id": args.run_id, "node": "evo", "model": "mock"}, RunDir(Path("/nonexistent")))
            result, removed, left, detail = ops.cleanup(None, None, node, args.run_id)
    if not gone or lost:
        result, detail = "unproven", lost or "an agent or its tunnel may still live"
    print(f"removed: {', '.join(removed) or 'none'}")
    print(f"left: {'unknown' if left is None else (', '.join(left) or 'none')}")
    print(f"cleanup:{result}" + (f": {detail}" if result == "unproven" else ""))
    return 0 if result == "clean" and not failed else 1


VERBS = {"start": cmd_start, "watch": cmd_watch, "send": cmd_send, "cancel": cmd_cancel, "stop": cmd_stop,
         "follow-up": cmd_follow_up, "finalize": cmd_finalize, "status": cmd_status,
         "teardown": cmd_teardown, "cleanup": cmd_cleanup}


def main(argv: list[str] | None = None) -> int:
    """Why: the single entry point of `tc-run`.
    What: parse `argv`, run the verb, map refusals to exit 1 and an
    unbuilt node (`--node aws`) to exit 2.
    Test: `tests.test_flow.FlowTest.test_full_rehearsal_flow`, `tests.test_nodes.CliTest`.
    """
    args = _parser().parse_args(argv)
    if args.verb == "_agent":
        from . import agent

        return agent.run(args.run_dir)
    try:
        code = VERBS[args.verb](args)
    except NotImplementedError as exc:
        print(f"tc-run: {exc}", file=sys.stderr)
        return 2
    except (UsageError, NodeError, OSError, ValueError) as exc:
        print(f"tc-run: {exc}", file=sys.stderr)
        code = 1
    try:                                                        # #14192: every verb, so a new one cannot forget it
        rd = RunDir.for_id(args.run_id) if getattr(args, "run_id", None) else None
        return max(code, records.report(rd, args.verb) if rd and rd.exists() else 0)
    except (OSError, ValueError) as exc:
        print(f"tc-run: {exc}", file=sys.stderr)
        return 1
