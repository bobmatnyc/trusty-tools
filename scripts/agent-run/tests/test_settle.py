"""The cleanup verdict and the order of fetch and delete, with a backend that is scripted (#14589)."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from typing import IO
from unittest import mock

from agent_run import keeper, settle
from agent_run.backend import BackendError, Fetched
from agent_run.rundir import RunDir, new_run_id


Files = dict[str, bytes]


class Scripted:
    """`looks`: one answer per look, the last one repeats; an exception is raised."""

    def __init__(self, looks: list[list[str] | BackendError], got: Files | str | None = None) -> None:
        self.looks, self.got, self.calls = looks, got, list[str]()

    def check(self) -> None:
        pass

    def prepare(self, run_id: str, bundle: IO[bytes]) -> None:
        pass

    def run(self, run_id: str, model_socket: str) -> subprocess.Popen[bytes]:
        raise NotImplementedError

    def fetch(self, run_id: str, into: Path, limit: int) -> Fetched:
        self.calls.append("fetch")
        if self.got is None:
            raise BackendError("away")
        if self.got == "running" or self.got == "absent":
            return Fetched("running" if self.got == "running" else "absent", {})
        assert isinstance(self.got, dict)
        for name, data in self.got.items():
            (into / name).write_bytes(data)
        return Fetched("done", {name: into / name for name in self.got})

    def remove(self, run_id: str) -> None:
        self.calls.append("remove")

    def look(self, run_id: str) -> list[str]:
        self.calls.append("look")
        answer = self.looks.pop(0) if len(self.looks) > 1 else self.looks[0]
        if isinstance(answer, BackendError):
            raise answer
        return answer


def work(patch: bytes = b"diff", **node: object) -> Files:
    record = {"reason": "exited", "detail": "", "exit_code": 0, "agent_s": 1.0, "killed": True,
              "patch_sha256": hashlib.sha256(b"diff").hexdigest(), "missing": [], "missing_count": 0, "ignored": [],
              "ignored_count": 0, **node}
    log = json.dumps({"type": "result", "is_error": False}).encode()
    return {"node.json": json.dumps(record).encode(), "agent.log": log, "patch.diff": patch}


class SettleTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for patch in (mock.patch.dict(os.environ, {"AGENT_RUNS_DIR": tmp.name}), mock.patch.object(settle, "LOOK_S", 0)):
            patch.start()
            self.addCleanup(patch.stop)
        self.rd = RunDir(new_run_id())
        self.rd.path.mkdir()
        self.rd.write_json("state.json", {**self.rd.state(), "launched": True})
        self.rd.write_json("run.json", {"patch_limit": 1 << 20, "keep_s": 3600.0, "silence_s": 5.0})
        fd = self.rd.lock()
        assert fd is not None
        self.fd = fd
        self.addCleanup(self.closed, fd)

    @staticmethod
    def closed(fd: int) -> None:
        try:
            os.close(fd)
        except OSError:
            pass

    def test_clean_needs_a_look_that_saw_nothing(self) -> None:
        for look, want in (([], "clean"), (["folder"], "left"), (BackendError("no answer"), "not proven")):
            self.assertEqual(settle.clean_up(Scripted([look]), "r")["result"], want)

    def test_a_later_result_looks_again_until_it_is_proven(self) -> None:
        backend = Scripted([BackendError("no answer"), []], work())
        self.assertEqual(settle.settle(backend, self.rd, 0)["cleanup"]["result"], "not proven")
        out = settle.settle(backend, self.rd, 0)
        self.assertEqual((out["status"], out["cleanup"]["result"], backend.calls.count("fetch")), ("ok", "clean", 1))

    def test_nothing_is_deleted_before_the_work_is_here(self) -> None:
        for got in (None, work(patch=b"cut"), "running", {}):
            backend = Scripted([[]], got)
            out = settle.settle(backend, self.rd, 0)
            self.assertEqual((out["status"], out["work"]), ("unreachable", "not collected"))
            self.assertEqual((out["cleanup"]["result"], set(backend.calls)), ("not proven", {"fetch"}))

    def test_a_lost_patch_and_a_failed_kill_are_never_ok(self) -> None:
        out = settle.settle(Scripted([[]], work(patch_sha256=None)), self.rd, 0)
        self.assertEqual((out["status"], out["work"], out["patch"]), ("lost", "lost", "unknown"))
        (self.rd.path / "result.json").unlink()
        self.assertEqual(settle.settle(Scripted([["agent processes"]], work(killed=False)), self.rd, 0)["status"],
                         "kill_failed")

    def test_work_that_is_partly_there_is_named(self) -> None:
        out = settle.settle(Scripted([[]], work(missing=["x: y"], missing_count=1, ignored_count=1)), self.rd, 0)
        self.assertEqual((out["work"], out["missing"]), ("partial", ["x: y"]))

    def test_a_finished_record_counts_even_if_the_keeper_died_before_it_noted_the_start(self) -> None:
        self.rd.write_json("state.json", {**self.rd.state(), "launched": False})
        out = settle.settle(Scripted([[]], work()), self.rd, 0)
        self.assertEqual((out["status"], out["work"]), ("ok", "saved"))

    def test_work_that_is_not_collected_names_the_time_of_its_deletion(self) -> None:
        now = time.time()
        out = settle.settle(Scripted([[]]), self.rd, 0)
        self.assertIn(out["kept_until"], out["detail"])
        stamp = time.strftime("%Y-%m-%dT%H:%M", time.gmtime(now + 3600 - settle.CUT_S))
        self.assertTrue(out["kept_until"].startswith(stamp), out["kept_until"])

    def collect(self, backend: Scripted, naps: list[float]) -> None:
        """The keeper's loop with a clock that moves only while it sleeps."""
        clock = [time.time()]

        def nap(seconds: float) -> None:
            naps.append(seconds)
            clock[0] += seconds
            if len(naps) == 100:
                backend.got = work()
        real = mock.Mock(sleep=nap, time=lambda: clock[0])
        with mock.patch.object(keeper, "time", real), mock.patch.object(settle, "SETTLE_S", 0), \
                mock.patch.object(settle, "wait_fetch", lambda b, rd, w, into: b.fetch("r", into, 0)):
            keeper.collect(backend, self.rd, self.fd)

    def test_the_keeper_asks_again_until_the_link_is_back(self) -> None:
        naps: list[float] = []
        self.collect(Scripted([[]]), naps)      # 100 naps of 30 s: the link was away for 50 minutes
        out = settle.read_result(self.rd)
        assert out
        self.assertEqual((out["work"], out["cleanup"]["result"], len(naps)), ("saved", "clean", 100))

    def test_the_keeper_gives_up_only_after_the_node_has_deleted_the_work(self) -> None:
        self.rd.write_json("run.json", {**self.rd.run(), "keep_s": 600.0})
        naps: list[float] = []
        self.collect(Scripted([[]]), naps)
        self.assertGreaterEqual(sum(naps), 600)
        self.assertLess(len(naps), 30)


if __name__ == "__main__":
    unittest.main()
