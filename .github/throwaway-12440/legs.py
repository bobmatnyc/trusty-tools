"""THROWAWAY #12440, never merge. Runs both legs under each load level; the workflow header says how to read it.

  legs.py run <replica> <legs dir> <out dir>   all passes of one replica, then its table; exit 1 unless all PASS
  legs.py table <result.json>                  the table again, for a run that was cut short
  legs.py combine <dir> <replica>...           one table over the replicas, and the reading per load level

Processes are ended by pid only. A pass's processes are the node process this script starts, every descendant seen
in a `ps` snapshot (taken about once a second), and every member of a process group led by one of those. The group
catches an orphan whose parent died between two snapshots. A pid counts only with the start time first seen for it,
so a reused pid is never touched.
"""
import json
import math
import os
import re
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

TESTS = {
    "test_agent_marks.mjs":
        "the agent's opened tab is grouped and its marks pass clicks through and stay out of screenshots",
    "test_background_click.mjs": "a trusted click lands on a link and a button in a background tab",
    "test_streamed_read.mjs": "a background tab's read returns the streamed content, not the fallback",
}
SUITE = "crates/trusty-browser/tests/extension"
CORES = os.cpu_count() or 1
BURNERS = {"none": 0, "light": max(1, CORES - 1), "heavy": 2 * CORES}
# Each burner ends itself after 10 minutes, so it cannot outlive a killed run for long.
BURNER = ["perl", "-e", "alarm 600; 1 while 1"]
# Every order is followed by its mirror image, and replica B starts with the other leg.
ORDERS = [("none", "CFFC"), ("light", "CFFCFCCF"), ("heavy", "CFFC")]
PASS_CAP = 300     # the tests' own timeouts add up to 240 s; the cap only ends a node that outlives them
BUDGET = 78 * 60   # no pass starts unless a capped pass still fits; the rest is reported NOT RUN


def say(text=""):
    print(text, flush=True)


def snapshot():
    """pid -> (ppid, pgid, start time, state, command) for every process."""
    out = subprocess.run(["ps", "-axo", "pid=,ppid=,pgid=,lstart=,stat=,comm="], check=True, text=True,
                         errors="replace", stdout=subprocess.PIPE, env={**os.environ, "LC_ALL": "C"}).stdout
    table = {}
    for line in out.splitlines():
        fields = line.split(None, 9)
        if len(fields) < 9:
            continue
        pid, ppid, pgid, *start, stat = fields[:9]
        comm = "".join(fields[9:])
        table[int(pid)] = (int(ppid), int(pgid), " ".join(start), stat, comm)
    return table


class Tracker:
    """The processes the tests started, by pid and start time. One instance serves every pass of a run."""

    def __init__(self):
        self.seen, self.groups, self.lock = {}, set(), threading.Lock()

    def look(self):
        """Take a snapshot, record new descendants, and return the live tracked ones."""
        with self.lock:
            table = snapshot()
            ours = {pid for pid, start in self.seen.items() if pid in table and table[pid][2] == start}
            grew = True
            while grew:
                self.groups |= {pid for pid in ours if table[pid][1] == pid}
                new = {pid for pid, row in table.items()
                       if pid not in ours and (row[0] in ours or row[1] in self.groups)}
                ours |= new
                grew = bool(new)
            self.seen.update({pid: table[pid][2] for pid in ours})
            # An empty group's number can be reused by a stranger, so it is forgotten.
            self.groups &= {row[1] for row in table.values()}
            return {pid: table[pid] for pid in ours if not table[pid][3].startswith("Z")}, table

    def start(self, command, **how):
        with self.lock:
            proc = subprocess.Popen(command, process_group=0, **how)
            self.groups.add(proc.pid)
            return proc

    def clean(self):
        """End every live tracked process by pid. Returns what is still alive after about 10 s."""
        for _ in range(20):
            alive, _table = self.look()
            if not alive:
                break
            for pid in alive:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            time.sleep(0.5)
        return self.look()[0]


class Load:
    def __init__(self, count):
        self.procs = [subprocess.Popen(BURNER) for _ in range(count)]

    def sample(self):
        """(live burners, their CPU seconds)."""
        if not self.procs:
            return 0, 0.0
        out = subprocess.run(["ps", "-o", "stat=,time=", "-p", ",".join(str(p.pid) for p in self.procs)],
                             text=True, stdout=subprocess.PIPE, env={**os.environ, "LC_ALL": "C"}).stdout
        rows = [line.split() for line in out.splitlines()]
        live = [clock for stat, clock in rows if not stat.startswith("Z")]
        return len(live), sum(sum(float(part) * 60 ** i for i, part in enumerate(reversed(re.split("[:-]", c))))
                              for c in live)

    def stop(self):
        for proc in self.procs:
            proc.kill()
        for proc in self.procs:
            proc.wait()


def active(count, before, after, wall):
    """The burners' share of the machine, and whether that is a real load: all alive, half their maximum or more."""
    share = 100 * (after[1] - before[1]) / (wall * CORES) if wall > 0 else 0.0
    full = 100 * min(count, CORES) / CORES
    return share, before[0] == count == after[0] and share >= full / 2


def judge(tap, name):
    """ok, HANG (the test hit its own timeout), FAILED (any other failure), or MISSING (absent, skipped, todo)."""
    lines = tap.splitlines()
    for i, line in enumerate(lines):
        if re.fullmatch(r"ok \d+ - " + re.escape(name), line):
            return "ok"
        if re.fullmatch(r"not ok \d+ - " + re.escape(name), line):
            detail = "\n".join(lines[i + 1:i + 9])
            return "HANG" if "testTimeoutFailure" in detail else "FAILED"
    return "MISSING"


def last_step(events, passed):
    """Where one test was when it timed out, failed or ended, and how many page_reads were refused NotPainted."""
    current, since, reads, refused, end = "no step logged", None, 0, 0, None
    for e in events:
        end = e["t"]
        if not passed and (e["event"] == "abort" or e["op"] == "close the browser"):
            break
        if e["event"] == "begin":
            reads += e["op"] == "page_read"
            current = f"in page_read #{reads}" if e["op"] == "page_read" else f"in {e['op']}"
        elif e["event"] == "end":
            refused += e.get("refusal") == "NotPainted"
            current = f"after {e['op']}"
        elif e["event"] == "mark":
            current = e["op"]
        else:
            continue
        since = e["t"]
    if since is not None and not passed:
        current += f" for {(end - since) / 1000:.1f}s"
    return current, refused


def one_pass(tracker, row, tree, out):
    level, count = row["level"], BURNERS[row["level"]]
    stem = out / f"{row['seq']:02d}-{level}-{row['leg']}"
    steps_file, tap_file = Path(f"{stem}.steps.jsonl"), Path(f"{stem}.tap")
    steps_file.write_text("")
    first = snapshot()
    row["load_before"] = round(os.getloadavg()[0], 1)
    load = Load(count)
    proc, capped, stop = None, False, threading.Event()

    def watch():
        try:
            while not stop.wait(1):
                tracker.look()
        except Exception as error:
            row["watch_error"] = repr(error)

    watcher = threading.Thread(target=watch, daemon=True)
    try:
        if count:
            time.sleep(3)
        before, began = load.sample(), time.monotonic()
        with open(tap_file, "wb") as sink:
            proc = tracker.start(["node", "--test", "--test-concurrency=1", "--test-reporter=tap",
                                  *(f"{SUITE}/{name}" for name in TESTS)], cwd=tree, stdin=subprocess.DEVNULL,
                                 stdout=sink, stderr=subprocess.STDOUT,
                                 env={**os.environ, "STEP_LOG": str(steps_file)})
        watcher.start()
        try:
            code = proc.wait(PASS_CAP)
        except subprocess.TimeoutExpired:
            code, capped = None, True
        row["wall"] = round(time.monotonic() - began, 1)
        after = load.sample()
        row["load_after"] = round(os.getloadavg()[0], 1)
    finally:
        load.stop()
        stop.set()
        if watcher.is_alive():
            watcher.join()
    time.sleep(2)  # processes already on their way out are not leftovers
    alive, table = tracker.look()
    left = tracker.clean()
    row["leftovers"], row["leftovers_after"] = len(alive), len(left)
    if capped:
        proc.wait()

    say(tap_file.read_text(errors="replace").rstrip())
    events = []
    for line in steps_file.read_text(errors="replace").splitlines():
        try:
            events.append(json.loads(line))
        except ValueError:
            say(f"  unreadable step line: {line[:200]}")
    say("steps:")
    for e in events:
        extra = {k: v for k, v in e.items() if k not in ("t", "test", "event", "op", "id")}
        clock = time.strftime("%H:%M:%S", time.gmtime(e["t"] / 1000)) + f".{e['t'] % 1000:03d}"
        say(f"  {clock} {e['test']} {e['event']} {e.get('op', '')} {json.dumps(extra) if extra else ''}".rstrip())

    faults, last, hung = [], [], []
    tap = tap_file.read_text(errors="replace")
    for name, title in TESTS.items():
        mine = [e for e in events if e["test"] == name]
        result = judge(tap, title)
        where, refused = last_step(mine, result == "ok")
        if result == "MISSING" and capped:
            result = "HANG(node outlived the test timeouts)"
        if result != "ok":
            faults.append(f"{result} {name}")
        if result.startswith("HANG"):
            hung.append({"test": name, "step": where, "not_painted": refused})
            where += f", {refused} NotPainted before it"
        last.append(f"{name[5:-4]}: {where}")
    reads = [e for e in events if e["event"] == "end" and e["op"] == "page_read"]
    row["reads"] = len(reads)
    row["not_painted"] = sum(e.get("refusal") == "NotPainted" for e in reads)
    row["unpainted_ok"] = sum(e.get("ok") is True and bool(e.get("unpainted")) for e in reads)
    if capped:
        faults.append(f"node ended by the {PASS_CAP} s cap")
    elif code != 0 and not faults:
        faults.append(f"node exit {code}")
    share, on = active(count, before, after, row["wall"])
    row["share"] = round(share)
    row["valid"] = on or not count
    if not row["valid"]:
        faults.append(f"LOAD NOT ACTIVE ({after[0]}/{count} burners)")
    if "watch_error" in row:
        faults.append(f"process watch stopped: {row['watch_error']}")
    if left:
        faults.append(f"{len(left)} leftovers could not be ended")
    row.update(verdict="FAIL: " + "; ".join(faults) if faults else "PASS", last=" | ".join(last), hung=hung)

    say(f"leftovers: {len(alive)} before cleanup, {len(left)} after")
    for pid, (ppid, pgid, start, _stat, comm) in alive.items():
        say(f"  ended pid {pid} ppid {ppid} pgid {pgid} started {start}: {comm}")
    # Not ended and not counted: a test process that escaped both the tree and the group would show up here.
    others = {pid: r for pid, r in table.items() if pid not in alive and pid != os.getpid() and r[0] != os.getpid()
              and (pid not in first or first[pid][2] != r[2])}
    say(f"other processes started during the pass and still alive, left alone: {len(others)}")
    for pid, r in list(others.items())[:15]:
        say(f"  pid {pid} ppid {r[0]}: {r[4]}")


def table(rows):
    say("replica seq level leg | verdict | wall | load share | load average before>after | "
        "leftovers before>after cleanup | page_reads, NotPainted, ok-but-unpainted | last step per test")
    for r in rows:
        head = f"{r['replica']} {r['seq']:02d} {r['level']} {r['leg']} | {r['verdict']}"
        if "wall" not in r:
            say(head)
            continue
        say(f"{head} | {r['wall']}s | {r['share']}% of {r['cores']} cores | {r['load_before']}>{r['load_after']} | "
            f"{r['leftovers']}>{r['leftovers_after']} | {r['reads']}, {r['not_painted']}, {r['unpainted_ok']} | "
            f"{r['last']}")


def run(replica, legs, out):
    out.mkdir(parents=True, exist_ok=True)
    result = out / f"result-{replica}.json"
    swap = {"A": {"C": "control", "F": "fix"}, "B": {"C": "fix", "F": "control"}}[replica]
    plan = [(level, swap[letter]) for level, order in ORDERS for letter in order]
    # Every pass is on record from the start, so a run cut short shows what is missing.
    rows = [{"replica": replica, "seq": i, "level": level, "leg": leg, "cores": CORES, "valid": False, "hung": [],
             "verdict": "NOT RUN (the run was cut short)"} for i, (level, leg) in enumerate(plan, 1)]
    tracker, deadline = Tracker(), time.monotonic() + BUDGET
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    result.write_text(json.dumps(rows))
    try:
        for row in rows:
            say(f"::group::{replica} {row['seq']:02d} {row['level']} {row['leg']}")
            left = tracker.clean()
            say(f"leftovers at the start: {len(left)}")
            if left:
                row["verdict"] = f"NOT RUN ({len(left)} leftovers from an earlier pass)"
            elif deadline - time.monotonic() < PASS_CAP + 30:
                row["verdict"] = "NOT RUN (out of time)"
            else:
                try:
                    one_pass(tracker, row, legs / row["leg"], out)
                except Exception as error:  # one broken pass must not hide the others
                    row.update(verdict=f"FAIL: harness error {error!r}", valid=False)
                    row.pop("wall", None)
            say("::endgroup::")
            say(f"RESULT {replica} {row['seq']:02d} {row['level']} {row['leg']}: {row['verdict']}")
            result.write_text(json.dumps(rows))
    finally:
        tracker.clean()
    say(f"== replica {replica}")
    table(rows)
    return all(r["verdict"] == "PASS" for r in rows)


def fisher(a, n, b, m):
    """One-sided Fisher exact p: chance of `a` or more of the a+b hangs falling in the first leg."""
    k = a + b
    return sum(math.comb(n, i) * math.comb(m, k - i) for i in range(a, min(n, k) + 1) if k - i <= m) / math.comb(n + m, k)


def reading(f, n, c, m):
    """The reading of one load level: f of n fix passes and c of m control passes hung."""
    if not n or not m:
        return "INCONCLUSIVE: a leg has no valid pass"
    if f == c == 0:
        return "NEITHER HANGS"
    if f / n > c / m and fisher(f, n, c, m) < 0.05:
        return "ONLY THE FIX HANGS" if c == 0 else "THE FIX HANGS MORE"
    if c / m > f / n and fisher(c, m, f, n) < 0.05:
        return "ONLY THE CONTROL HANGS" if f == 0 else "THE CONTROL HANGS MORE"
    if 2 * f >= n and 2 * c >= m:
        return "BOTH HANG"
    return "INCONCLUSIVE: some hangs, too few to separate the legs"


def combine(where, replicas):
    rows, complete = [], True
    for replica in replicas:
        found = list(where.rglob(f"result-{replica}.json"))
        if found:
            rows += json.loads(found[0].read_text())
        else:
            complete = False
            say(f"MISSING: no result of replica {replica}")
    table(rows)
    for level, _order in ORDERS:
        say(f"\n== {level}")
        counts = []
        for leg in ("fix", "control"):
            mine = [r for r in rows if r["level"] == level and r["leg"] == leg]
            valid = [r for r in mine if r["valid"]]
            hung = [r for r in valid if r["hung"]]
            other = [r for r in valid if not r["hung"] and r["verdict"] != "PASS"]
            counts += [len(hung), len(valid)]
            say(f"{leg}: {len(hung)} of {len(valid)} valid passes hung, {len(other)} failed without a hang, "
                f"{len(mine) - len(valid)} not valid or not run")
            for r in hung:
                for h in r["hung"]:
                    say(f"  {r['replica']} {r['seq']:02d} {h['test']}: {h['step']}, {h['not_painted']} NotPainted before it")
        say(f"reading: {reading(*counts)}")
    return complete and bool(rows) and all(r["verdict"] == "PASS" for r in rows)


if __name__ == "__main__":
    verb, *args = sys.argv[1:]
    if verb == "run":
        good = run(args[0], Path(args[1]).resolve(), Path(args[2]).resolve())
    elif verb == "table":
        table(json.loads(Path(args[0]).read_text()))
        good = True
    elif verb == "combine":
        good = combine(Path(args[0]), args[1:])
    else:
        sys.exit(f"unknown verb {verb}")
    sys.exit(0 if good else 1)
