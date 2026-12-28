"""What only the real node can show; skipped without AGENT_RUN_TEST_REAL=1 (#14589).

The model and the agent stay fake. Load: at most 256 MiB of memory, half a CPU to one CPU, a few seconds per test, and
no test comes near the node's disk size. The sandbox probe is in `test_flow`, the odd trees are in `test_hostile`.
"""

from __future__ import annotations

import json
import signal
import unittest
from pathlib import Path

from .base import REAL, NodeCase
from .test_hostile import TRAP

EAT = "python3 -c \"b = bytearray(SIZE << 20); b[::4096] = b'x' * len(b[::4096])\" && echo NAME >> memory.txt; "
SPIN = r"""cat > spin.py <<'END'
import multiprocessing, time
def spin(out):
    end = time.monotonic() + 4
    while time.monotonic() < end:
        pass
    out.put(time.process_time())
if __name__ == "__main__":
    out = multiprocessing.SimpleQueue()
    jobs = [multiprocessing.Process(target=spin, args=(out,)) for _ in range(2)]
    [j.start() for j in jobs]
    print("used", sum(out.get() for _ in jobs))
END
python3 spin.py > cpu.txt 2>&1"""


@unittest.skipUnless(REAL, "needs the real node")
class RealNodeTest(NodeCase):
    def patch_of(self, *commands: str, more: tuple[str, ...] = ()) -> tuple[dict, str]:
        run_id = self.start(self.model(*commands), *more)
        _, out = self.result(run_id)
        self.assertEqual(out["cleanup"]["result"], "clean", out)
        return out, Path(out["patch"]).read_text()

    def node_pids(self, run_id: str) -> list[str]:
        return self.on_node(f"ps -A -ww -o pid=,args= | grep -E '^ *[0-9]+ [^ ]*python[^ ]* -I -B /var/tmp/agent-run-"
                            f"{run_id}/supervisor.py run' | sort -n | awk '{{print $1}}'").split()

    def test_the_memory_limit_stops_a_program_that_wants_more(self) -> None:
        _, patch = self.patch_of(EAT.replace("SIZE", "32").replace("NAME", "small"),
                                 EAT.replace("SIZE", "400").replace("NAME", "big"), more=("--mem", "256M"))
        self.assertIn("+small", patch)
        self.assertNotIn("+big", patch)

    def test_the_cpu_limit_holds_for_two_busy_processes(self) -> None:
        _, patch = self.patch_of(SPIN, more=("--cpus", "0.5"))
        used = [float(x.split()[1]) for x in patch.splitlines() if x.startswith("+used")]
        self.assertEqual(len(used), 1, patch)
        self.assertGreater(used[0], 0.5)
        self.assertLess(used[0], 3.0)               # 4 s of half a CPU are 2 s; without the limit it is 8 s

    def test_the_scope_carries_the_limits_and_not_the_task(self) -> None:
        (self.tmp / "task.txt").write_text(f"task-text-{self.nap}\n")
        run_id = self.start(self.model(self.busy()))
        self.until(self.napping, 60)
        unit = f"agent-run-{run_id}.scope"
        shown = self.on_node(f"systemctl --user show {unit} -p Description -p MemoryMax -p RuntimeMaxUSec -p TasksMax")
        self.assertIn(f"Description=agent-run agent-run-{run_id}", shown)
        self.assertIn(f"MemoryMax={1 << 30}", shown)
        self.assertNotIn("RuntimeMaxUSec=infinity", shown)
        self.tool("stop", run_id)
        # counted on the node, so that no other line of its journal comes here
        read = "{ journalctl --user --since -5min --no-pager -o cat; journalctl --since -5min --no-pager -o cat; }"

        def lines(text: str) -> int:
            return int(self.on_node(f"{read} 2>/dev/null | grep -cF -e '{text}'").strip())
        self.assertGreater(lines(f"agent-run-{run_id}"), 0, "the journal cannot be read, so this shows nothing")
        self.assertEqual(lines(f"task-text-{self.nap}"), 0)

    def test_systemd_ends_a_scope_by_itself(self) -> None:
        unit = f"agent-run-test-{self.nap.replace('.', '-')}.scope"
        self.addCleanup(self.on_node, f"systemctl --user kill -s KILL {unit}; systemctl --user stop {unit}")
        self.on_node(f"nohup systemd-run --user --scope --quiet --collect --unit={unit} -p RuntimeMaxSec=3 "
                     f"setsid sleep {self.nap} >/dev/null 2>&1 </dev/null &")
        self.until(self.napping, 3)
        self.until(lambda: not self.napping(), 20)

    def test_the_agent_ends_when_supervisor_and_janitor_are_both_killed(self) -> None:
        run_id = self.start(self.model(self.busy()), "--wall-s", "20")
        self.until(self.napping, 60)
        for pid in self.pids(f"_keep {run_id}"):
            self.signal(pid, signal.SIGSTOP)
        pids = self.node_pids(run_id)
        self.assertEqual(len(pids), 2)
        self.on_node("kill -9 " + " ".join(pids))
        self.until(lambda: not self.napping(), 100)         # at the latest by RuntimeMaxSec, 80 s after the start
        for pid in self.pids(f"_keep {run_id}"):
            self.signal(pid, signal.SIGCONT)
        code, out = self.result(run_id)
        self.assertEqual((code, out["status"], out["work"]), (1, "unreachable", "saved"), out)
        self.assertIn("+kept", Path(out["patch"]).read_text())
        self.assert_nothing_left(run_id)

    def test_no_program_of_the_agent_runs_outside_when_the_work_is_saved_after_a_crash(self) -> None:
        trap = f"/var/tmp/agent-run-trap-{self.nap}"
        run_id = self.start(self.model(TRAP.replace("TRAPFILE", trap), self.busy()))
        self.until(self.napping, 60)
        self.on_node(f"kill -9 {self.node_pids(run_id)[0]}")
        code, out = self.result(run_id)
        self.assertEqual((code, out["work"]), (1, "partial"), out)
        self.assertIn("+two", Path(out["patch"]).read_text())
        self.assertEqual(self.on_node(f"ls {trap}"), "")
        self.assertEqual(json.loads(self.tool("status", run_id).stdout)["cleanup"], "clean")

    def test_the_model_socket_is_the_node_users_only(self) -> None:
        run_id = self.start(self.model(self.busy()))
        self.until(self.napping, 60)
        shown = self.on_node(f"stat -c '%a %F' /var/tmp/agent-run-{run_id} /var/tmp/agent-run-{run_id}/sock "
                             f"/var/tmp/agent-run-{run_id}/sock/s").splitlines()
        self.assertEqual(shown[:2], ["700 directory", "700 directory"])
        self.assertIn("socket", shown[2])
        self.tool("stop", run_id)
        self.assertEqual(self.on_node(f"grep {run_id} /proc/net/unix"), "")


if __name__ == "__main__":
    unittest.main()
