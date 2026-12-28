"""The cleanup verdict and the order of fetch and delete, with a backend that is scripted (#14589)."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import tempfile
import unittest
from unittest import mock

from agent_run import settle
from agent_run.backend import BackendError, Fetched
from agent_run.rundir import RunDir, new_run_id


class Scripted:
    """`looks`: one answer per look, the last one repeats; an exception is raised."""

    def __init__(self, looks: list[list[str] | BackendError], got: Fetched | None = None) -> None:
        self.looks, self.got, self.calls = looks, got, list[str]()

    def check(self) -> None:
        pass

    def prepare(self, run_id: str, bundle: bytes) -> None:
        pass

    def run(self, run_id: str, model_socket: str) -> subprocess.Popen[bytes]:
        raise NotImplementedError

    def fetch(self, run_id: str) -> Fetched:
        self.calls.append("fetch")
        if self.got is None:
            raise BackendError("away")
        return self.got

    def remove(self, run_id: str) -> None:
        self.calls.append("remove")

    def look(self, run_id: str) -> list[str]:
        self.calls.append("look")
        answer = self.looks.pop(0) if len(self.looks) > 1 else self.looks[0]
        if isinstance(answer, BackendError):
            raise answer
        return answer


def work(patch: bytes = b"diff", **node: object) -> Fetched:
    record = {"reason": "exited", "detail": "", "exit_code": 0, "agent_s": 1.0, "killed": True,
              "patch_sha256": hashlib.sha256(b"diff").hexdigest(), **node}
    log = json.dumps({"type": "result", "is_error": False}).encode()
    return Fetched("done", {"node.json": json.dumps(record).encode(), "agent.log": log, "patch.diff": patch})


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

    def test_clean_needs_a_look_that_saw_nothing(self) -> None:
        for look, want in (([], "clean"), (["folder"], "left"), (BackendError("no answer"), "not proven")):
            self.assertEqual(settle.clean_up(Scripted([look]), "r")["result"], want)

    def test_a_later_result_looks_again_until_it_is_proven(self) -> None:
        backend = Scripted([BackendError("no answer"), []], work())
        self.assertEqual(settle.settle(backend, self.rd, 0)["cleanup"]["result"], "not proven")
        out = settle.settle(backend, self.rd, 0)
        self.assertEqual((out["status"], out["cleanup"]["result"], backend.calls.count("fetch")), ("ok", "clean", 1))

    def test_nothing_is_deleted_before_the_work_is_here(self) -> None:
        for got in (None, work(patch=b"cut"), Fetched("running", {}), Fetched("done", {})):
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


if __name__ == "__main__":
    unittest.main()
