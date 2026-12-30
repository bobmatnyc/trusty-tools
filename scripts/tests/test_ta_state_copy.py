"""Tests for scripts/ta-state-copy.py, the assistants state copy dry run (#14729).

Every case builds a synthetic home in a temp dir and passes it as `home`, so no
default can resolve to the real user home.
Run: python3 -I -m unittest discover -s scripts/tests -p 'test_ta_state_copy.py'
"""
import builtins
import contextlib
import fcntl
import importlib.util
import io
import json
import os
import shutil
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location("ta_state_copy", SCRIPTS / "ta-state-copy.py")
tool = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(tool)
# scripts/ta_state_counts.py, loaded by the CLI; a one-file script (before the split) is its own.
counts = getattr(tool, "counts", tool)

SECRET = "owner-token-secret-0123456789abcdef"
THREAD_TEXT = "thread text that must never be read"
BAD_LINE = "not json BAD-PLAN-LINE-SECRET {"
THREAD_NAMES = ("thread-zq1.json", "thread-dir-zq2", "thread-zq3.json")
GATEWAY_REL = "Library/Application Support/Trusty Mobile Gateway"


def plan(kind):
    return json.dumps({"kind": kind, "v": 1, "id": "0123456789ab", "prompt": "private prompt"})


class Fixture:
    """A synthetic user home: two assistant homes, a gateway, excluded files."""

    def __init__(self, root):
        self.home = Path(root) / "home"
        self.assistants = self.home / "trusty-agents"
        self.gateway = self.home / GATEWAY_REL
        izzie = self.assistants / "izzie" / "stores"
        self.threads = izzie / "threads"
        (self.threads / THREAD_NAMES[1]).mkdir(parents=True)
        (izzie / "plans.jsonl").write_text("\n".join([
            plan("created"), plan("created"), plan("fired"), plan("settled"),
            plan("k" * 41), plan("fired; secret-kind"), BAD_LINE, '["array"]', ""]) + "\n")
        (izzie / "plans.jsonl.lock").write_text("")
        (self.threads / THREAD_NAMES[0]).write_text(THREAD_TEXT)               # 35 bytes
        (self.threads / THREAD_NAMES[1] / THREAD_NAMES[2]).write_text("xy")    # 2 bytes
        (izzie / "contacts").mkdir()
        (izzie / "contacts" / "c.jsonl").write_text("12345")          # 5 bytes
        (izzie / "usage.jsonl").write_text("abc")                     # 3 bytes
        (izzie / "identity.sealed").write_text("sealed")
        (izzie.parent / "config.toml").write_text("k = 1\n")          # 6 bytes
        (izzie.parent / "Izzie chat 2026-12-01.md").write_text("chat")
        (self.assistants / "dot" / "stores").mkdir(parents=True)
        (self.assistants / ".hidden").mkdir()
        (self.gateway / "runtime").mkdir(parents=True)
        (self.gateway / "runtime" / "mobile_gateway.py").write_text("print()\n")
        (self.gateway / "runtime" / "origin.txt").write_text("x")
        (self.gateway / "mac-unlock.sealed").write_text("sealed")
        (self.gateway / "access.json").write_text("1234")
        token = self.gateway / "owner-token"
        token.write_text(SECRET)
        token.chmod(0o600)
        self.token = token
        self.data = self.home / "Library/Application Support/trusty-agents"
        (self.data / "private-profiles").mkdir(parents=True)
        (self.data / "private-profiles" / "izzie.json").write_text("0123456789")  # 10 bytes
        (self.data / "private-profiles" / "session.tmp").write_text("never copied")
        (self.data / "private-profiles" / ".env.local").write_text("never copied")
        (self.data / "okf-index-state").write_text("seen")                         # 4 bytes
        (self.data / "trusty-agents-izzie.sock").write_text("not an entry")
        conn = sqlite3.connect(str(self.gateway / "devices.sqlite3"))
        conn.executescript("CREATE TABLE devices (id TEXT); CREATE TABLE okg_switch (on_ INTEGER);"
                           "INSERT INTO devices VALUES ('a'), ('b'), ('c'); INSERT INTO okg_switch VALUES (1);")
        conn.commit()
        conn.close()

    def args(self, *extra):
        # The data dir is the default one under `home`, so the argv also runs an older script.
        return ["--assistants-dir", str(self.assistants), "--gateway-dir", str(self.gateway), *extra]


def run(argv, home, environ=None):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = tool.main(argv, environ if environ is not None else {}, home)
    return code, out.getvalue(), err.getvalue()


class Base(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.addCleanup(self._restore_modes)
        self.fx = Fixture(self._tmp.name)
        self._chmods = []

    def chmod(self, path, mode):
        self._chmods.append((path, path.stat().st_mode))
        path.chmod(mode)

    def _restore_modes(self):
        for path, mode in reversed(self._chmods):
            path.chmod(mode)

    def dry(self, *extra):
        code, out, err = run(self.fx.args(*extra), self.fx.home)
        self.assertEqual(code, 0, err)
        return json.loads(out), err

    def _counts(self, name):
        path = Path(self._tmp.name) / name
        code, _, err = run(self.fx.args("--output", str(path)), self.fx.home)
        self.assertEqual(code, 0, err)
        return path


class Counts(Base):
    def test_plans_are_counted_by_kind(self):
        report, _ = self.dry()
        plans = report["homes"]["izzie"]["plans"]
        self.assertEqual(plans["by_kind"], {"created": 2, "fired": 1, "other": 2, "settled": 1})
        self.assertEqual((plans["records"], plans["bad"]), (6, 2))
        self.assertFalse(report["homes"]["dot"]["plans"]["present"])

    def test_threads_and_other_stores_count_files_and_bytes(self):
        home = self.dry()[0]["homes"]["izzie"]
        self.assertEqual(home["threads"], {"present": True, "files": 2, "bytes": 37})
        self.assertEqual(home["stores"], {"contacts": {"files": 1, "bytes": 5},
                                          "usage.jsonl": {"files": 1, "bytes": 3}})
        self.assertEqual(home["home_files"], {"files": 1, "bytes": 6})

    def test_homes_skip_dot_directories(self):
        self.assertEqual(sorted(self.dry()[0]["homes"]), ["dot", "izzie"])

    def test_gateway_rows_token_bits_and_runtime(self):
        gateway = self.dry()[0]["gateway"]
        self.assertEqual(gateway["devices"]["tables"], {"devices": 3, "okg_switch": 1})
        self.assertEqual(gateway["owner_token"], {"present": True, "mode": "0600", "regular_file": True})
        self.assertEqual(gateway["runtime"], {"present": True, "files": 2, "bytes": 9})
        self.assertEqual(gateway["other_files"], {"files": 1, "bytes": 4})

    def test_absent_owner_token_is_reported_absent(self):
        self.fx.token.unlink()
        self.assertFalse(self.dry()[0]["gateway"]["owner_token"]["present"])

    def test_the_devices_database_is_opened_read_only(self):
        with mock.patch.object(counts.sqlite3, "connect", wraps=sqlite3.connect) as connect:
            self.dry()
        uri = connect.call_args[0][0]
        self.assertTrue(uri.startswith("file://") and uri.endswith("?mode=ro"), uri)
        self.assertTrue(connect.call_args[1]["uri"])

    def test_assistants_dir_defaults_to_env_then_home(self):
        solo = Path(self._tmp.name) / "env-root"
        (solo / "solo").mkdir(parents=True)
        argv = ["--gateway-dir", str(self.fx.gateway)]
        code, out, err = run(argv, self.fx.home, {"TA_ASSISTANTS_DIR": str(solo)})
        self.assertEqual((code, sorted(json.loads(out)["homes"])), (0, ["solo"]), err)
        code, out, err = run([], self.fx.home)
        self.assertEqual(code, 0, err)
        report = json.loads(out)
        self.assertEqual(sorted(report["homes"]), ["dot", "izzie"])
        self.assertEqual(report["inputs"], {"assistants_dir": "default", "data_dir": "default",
                                            "gateway_dir": "default"})

    def test_summary_is_short_text(self):
        _, err = self.dry()
        self.assertIn("2 assistant home(s), 6 plan record(s), 2 thread file(s)", err)
        self.assertIn("owner-token present 0600", err)
        self.assertLessEqual(len(err.splitlines()), 4)


class Exclusions(Base):
    def test_exclude_list_is_shown_and_found_files_are_not_counted(self):
        report, err = self.dry()
        rules = {r["rule"]: r for r in report["exclude"]}
        self.assertEqual(sorted(rules), ["chat-export", "keychain", "lock", "secure-enclave"])
        self.assertIn("Izzie chat *.md", rules["chat-export"]["patterns"])
        for name in ("identity.sealed", "mac-unlock.sealed", "*.sealed"):
            self.assertIn(name, rules["secure-enclave"]["patterns"])
        self.assertIn("must be re-made on the target, not copied", rules["secure-enclave"]["reason"])
        self.assertEqual(report["never_scanned"], ["~/Downloads"])
        self.assertEqual(report["excluded_found"],
                         {"chat-export": 1, "keychain": 0, "lock": 1, "secure-enclave": 2})
        self.assertIn("must be re-made on the target, not copied", err)

    def test_excluded_names_match_case_insensitively(self):
        for name in ("izzie CHAT notes.md", "Dot chat x.md", "login.keychain-db", "x.SEALED", "a.lock"):
            self.assertIsNotNone(counts.excluded_rule(name), name)
        self.assertIsNone(counts.excluded_rule("plans.jsonl"))

    def test_an_input_under_downloads_is_refused(self):
        downloads = self.fx.home / "Downloads" / "trusty-agents"
        downloads.mkdir(parents=True)
        code, out, err = run(["--assistants-dir", str(downloads), "--gateway-dir", str(self.fx.gateway)],
                             self.fx.home)
        self.assertEqual((code, out), (tool.EXIT_USAGE, ""))
        self.assertIn("never scanned", err)


class NeverReads(Base):
    def _opened(self):
        seen = []
        real_open, real_os_open = builtins.open, os.open

        def spy_open(file, *a, **k):
            seen.append(str(file))
            return real_open(file, *a, **k)

        def spy_os_open(path, *a, **k):
            seen.append(str(path))
            return real_os_open(path, *a, **k)

        return seen, mock.patch("builtins.open", spy_open), mock.patch.object(tool.os, "open", spy_os_open)

    def test_token_and_threads_are_never_opened_or_printed(self):
        seen, p1, p2 = self._opened()
        with p1, p2:
            code, out, err = run(self.fx.args(), self.fx.home)
        self.assertEqual(code, 0, err)
        threads = self.fx.threads
        self.assertFalse([p for p in seen if p == str(self.fx.token) or p.startswith(str(threads))], seen)
        for text in (SECRET, THREAD_TEXT, "private prompt", BAD_LINE, "secret-kind"):
            self.assertNotIn(text, out + err)

    @unittest.skipIf(os.geteuid() == 0, "root reads a mode-0000 file")
    def test_unreadable_token_and_threads_still_count(self):
        self.chmod(self.fx.token, 0o000)
        thread = self.fx.threads / THREAD_NAMES[0]
        self.chmod(thread, 0o000)
        report, _ = self.dry()
        self.assertEqual(report["gateway"]["owner_token"]["mode"], "0000")
        self.assertEqual(report["homes"]["izzie"]["threads"]["files"], 2)


class Verify(Base):
    def test_identical_counts_match(self):
        source = self._counts("source.json")
        code, out, err = run(["--verify-against", str(source), "--counts", str(source)], self.fx.home)
        self.assertEqual(code, 0, err)
        self.assertEqual(json.loads(out)["verify"], "match")
        code, out, err = run(self.fx.args("--verify-against", str(source)), self.fx.home)
        self.assertEqual((code, json.loads(out)["differences"]), (0, []))

    def test_a_missing_thread_and_row_are_mismatches(self):
        source = self._counts("source.json")
        (self.fx.threads / THREAD_NAMES[0]).unlink()
        conn = sqlite3.connect(str(self.fx.gateway / "devices.sqlite3"))
        conn.execute("DELETE FROM devices WHERE id = 'a'")
        conn.commit()
        conn.close()
        target = self._counts("target.json")
        code, out, err = run(["--verify-against", str(source), "--counts", str(target)], self.fx.home)
        self.assertEqual(code, tool.EXIT_MISMATCH)
        keys = {d["key"]: (d["source"], d["target"]) for d in json.loads(out)["differences"]}
        self.assertEqual(keys["homes.izzie.threads.files"], (2, 1))
        self.assertEqual(keys["gateway.devices.tables.devices"], (3, 2))
        self.assertIn("mismatch", err)

    def test_a_backup_snapshot_count_file_is_accepted_and_compared(self):
        source = self._counts("source.json")
        snap = json.loads(source.read_text())
        for key in ("inputs", "exclude", "copied"):
            del snap[key]
        snap.update({"tool": "ta-backup-snapshot", "mode": "snapshot", "snapshot": "20261229T000000Z",
                     "never_copy": []})
        data_dir = snap.pop("data_dir")
        target = Path(self._tmp.name) / "counts.json"
        target.write_text(json.dumps(snap))
        code, out, err = run(["--verify-against", str(source), "--counts", str(target)], self.fx.home)
        self.assertEqual(code, tool.EXIT_MISMATCH, err)
        self.assertIn({"key": "data_dir.okf-index-state.present", "source": True, "target": "absent"},
                      json.loads(out)["differences"])
        snap["data_dir"] = data_dir
        target.write_text(json.dumps(snap))
        code, out, err = run(["--verify-against", str(source), "--counts", str(target)], self.fx.home)
        self.assertEqual((code, json.loads(out)["verify"]), (0, "match"), err)
        snap["homes"]["izzie"]["threads"]["files"] = 1
        target.write_text(json.dumps(snap))
        code, out, err = run(["--verify-against", str(target), "--counts", str(source)], self.fx.home)
        self.assertEqual(code, tool.EXIT_MISMATCH, err)
        self.assertEqual(json.loads(out)["differences"],
                         [{"key": "homes.izzie.threads.files", "source": 1, "target": 2}])
        snap["mode"] = "dry-run"
        target.write_text(json.dumps(snap))
        code, _, err = run(["--verify-against", str(target), "--counts", str(source)], self.fx.home)
        self.assertEqual(code, tool.EXIT_UNREADABLE, err)

    def test_host_local_gateway_keys_are_listed_not_compared(self):
        source = self._counts("source.json")
        data = json.loads(source.read_text())
        data["gateway"]["owner_token"] = {"present": False, "mode": None, "regular_file": False}
        data["gateway"]["runtime"] = {"present": False, "files": 0, "bytes": 0}
        data["gateway"]["other_files"] = {"files": 9, "bytes": 999}
        target = Path(self._tmp.name) / "target.json"
        target.write_text(json.dumps(data))
        code, out, err = run(["--verify-against", str(source), "--counts", str(target)], self.fx.home)
        report = json.loads(out)
        self.assertEqual((code, report["differences"]), (0, []), err)
        self.assertEqual([n["key"] for n in report["not_compared"]],
                         ["gateway.owner_token", "gateway.runtime", "gateway.other_files"])
        self.assertTrue(all(n["reason"] for n in report["not_compared"]))
        self.assertIn("not compared: gateway.owner_token", err)
        data["gateway"]["devices"]["tables"]["devices"] = 2
        target.write_text(json.dumps(data))
        code, out, _ = run(["--verify-against", str(source), "--counts", str(target)], self.fx.home)
        self.assertEqual((code, json.loads(out)["differences"]), (tool.EXIT_MISMATCH, [
            {"key": "gateway.devices.tables.devices", "source": 3, "target": 2}]))
        data["gateway"]["devices"]["tables"] = {}
        target.write_text(json.dumps(data))
        code, out, _ = run(["--verify-against", str(source), "--counts", str(target)], self.fx.home)
        self.assertEqual(code, tool.EXIT_MISMATCH)
        differences = json.loads(out)["differences"]
        self.assertIn({"key": "gateway.devices.tables", "source": "absent", "target": {}}, differences)
        self.assertIn({"key": "gateway.devices.tables.devices", "source": 3, "target": "absent"}, differences)
        self.assertFalse([d for d in differences if tool._not_compared(d["key"])])

    def test_a_count_file_that_is_not_a_dry_run_is_refused(self):
        bad = Path(self._tmp.name) / "bad.json"
        bad.write_text('{"tool": "other"}')
        code, _, err = run(["--verify-against", str(bad), "--counts", str(bad)], self.fx.home)
        self.assertEqual(code, tool.EXIT_UNREADABLE, err)


class ExitCodes(Base):
    def assertRefused(self, argv, code, needle):
        got, out, err = run(argv, self.fx.home)
        self.assertEqual((got, out), (code, ""), err)
        self.assertIn(needle, err)

    def test_copy_refuses(self):
        self.assertRefused(self.fx.args("--copy"), tool.EXIT_USAGE, "copy is not in this version")

    def test_missing_inputs(self):
        self.assertRefused(["--assistants-dir", str(self.fx.home / "nope"), "--gateway-dir",
                            str(self.fx.gateway)], tool.EXIT_MISSING, "missing input")
        self.assertRefused(["--assistants-dir", str(self.fx.assistants), "--gateway-dir",
                            str(self.fx.home / "nope")], tool.EXIT_MISSING, "gateway dir")
        (self.fx.gateway / "devices.sqlite3").unlink()
        self.assertRefused(self.fx.args(), tool.EXIT_MISSING, "devices database")
        self.assertRefused(["--verify-against", str(self.fx.home / "none.json"), "--counts",
                            str(self.fx.home / "none.json")], tool.EXIT_MISSING, "count file")

    @unittest.skipIf(os.geteuid() == 0, "root reads a mode-0000 file")
    def test_unreadable_plans_store(self):
        self.chmod(self.fx.assistants / "izzie" / "stores" / "plans.jsonl", 0o000)
        self.assertRefused(self.fx.args(), tool.EXIT_UNREADABLE, "unreadable store")

    @unittest.skipIf(os.geteuid() == 0, "root lists a mode-0000 directory")
    def test_unlistable_store_directory(self):
        self.chmod(self.fx.assistants / "izzie" / "stores" / "contacts", 0o000)
        self.assertRefused(self.fx.args(), tool.EXIT_UNREADABLE, "unreadable store")

    def test_corrupt_devices_database(self):
        (self.fx.gateway / "devices.sqlite3").write_bytes(b"not a database" * 100)
        self.assertRefused(self.fx.args(), tool.EXIT_UNREADABLE, "unreadable store")

    def _held(self, path):
        stream = open(path, "rb")
        self.addCleanup(stream.close)
        fcntl.flock(stream.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_held_plans_lock(self):
        self._held(self.fx.assistants / "izzie" / "stores" / "plans.jsonl")
        self.assertRefused(self.fx.args(), tool.EXIT_LOCKED, "lock held")

    def test_held_sibling_lock_file(self):
        self._held(self.fx.assistants / "izzie" / "stores" / "plans.jsonl.lock")
        self.assertRefused(self.fx.args(), tool.EXIT_LOCKED, "lock held")

    def test_held_devices_database(self):
        conn = sqlite3.connect(str(self.fx.gateway / "devices.sqlite3"), isolation_level=None)
        self.addCleanup(conn.close)
        conn.execute("BEGIN EXCLUSIVE")
        self.addCleanup(conn.execute, "ROLLBACK")
        with mock.patch.object(counts, "SQLITE_TIMEOUT_S", 0.05):
            self.assertRefused(self.fx.args(), tool.EXIT_LOCKED, "lock held")


def db_files(gateway):
    """{name: (bytes, mtime_ns)} for devices.sqlite3 and every file named after it."""
    return {p.name: (p.read_bytes(), p.stat().st_mtime_ns)
            for p in sorted(gateway.iterdir()) if p.name.startswith("devices.sqlite3")}


class FailClosed(Base):
    """#14732 review: every section is compared, and no unreadable store counts as 0."""

    def refused(self, argv, code, needle):
        got, out, err = run(argv, self.fx.home)
        self.assertEqual((got, out), (code, ""), err)
        self.assertIn(needle, err)
        self.assertEqual(len(err.splitlines()), 1, err)

    def verify(self, source, target):
        code, out, err = run(["--verify-against", str(source), "--counts", str(target)], self.fx.home)
        return code, json.loads(out) if out else None, err

    def write(self, name, data):
        path = Path(self._tmp.name) / name
        path.write_text(json.dumps(data))
        return path

    def test_every_section_in_either_file_is_compared(self):
        source = self._counts("source.json")
        data = json.loads(source.read_text())
        data["extra"] = {"files": 3, "bytes": 30}
        code, report, err = self.verify(self.write("dir.json", data), source)
        self.assertEqual((code, report["verify"]), (tool.EXIT_MISMATCH, "mismatch"), err)
        self.assertEqual(report["differences"], [{"key": "extra.bytes", "source": 30, "target": "absent"},
                                                 {"key": "extra.files", "source": 3, "target": "absent"}])
        data["extra"], data["more"] = {}, 0
        code, report, err = self.verify(source, self.write("dir.json", data))
        self.assertEqual((code, report["differences"]), (tool.EXIT_MISMATCH, [
            {"key": "extra", "source": "absent", "target": {}},
            {"key": "more", "source": "absent", "target": 0}]), err)
        future = json.loads(source.read_text())
        future["format"] = tool.FORMAT_VERSION + 1
        future = self.write("future.json", future)
        code, report, err = self.verify(future, future)
        self.assertEqual((code, report["verify"], report["differences"]),
                         (tool.EXIT_MISMATCH, "not comparable", []), err)
        self.assertIn({"key": "format", "blocks": True}, [{k: n[k] for k in n if k != "reason"}
                                                          for n in report["not_compared"]])

    def test_a_symlinked_assistant_home_is_refused(self):
        elsewhere = Path(self._tmp.name) / "elsewhere"
        (elsewhere / "stores").mkdir(parents=True)
        (elsewhere / "stores" / "plans.jsonl").write_text(plan("created") + "\n")
        link = self.fx.assistants / "linked"
        link.symlink_to(elsewhere, target_is_directory=True)
        self.refused(self.fx.args(), tool.EXIT_UNREADABLE, "linked is a symbolic link")
        link.unlink()
        link.symlink_to(Path(self._tmp.name) / "gone", target_is_directory=True)
        self.refused(self.fx.args(), tool.EXIT_UNREADABLE, "linked is a symbolic link")

    def test_a_dangling_plans_store_is_an_error_not_zero_counts(self):
        plans = self.fx.assistants / "izzie" / "stores" / "plans.jsonl"
        plans.unlink()
        plans.symlink_to(plans.with_name("gone.jsonl"))
        self.refused(self.fx.args(), tool.EXIT_UNREADABLE, "plans.jsonl is a symbolic link")

    @unittest.skipIf(os.geteuid() == 0, "root searches a mode-0600 directory")
    def test_an_unsearchable_store_or_assistants_dir_is_an_error(self):
        stores = self.fx.assistants / "solo" / "stores"
        stores.mkdir(parents=True)
        (stores / "plans.jsonl").write_text(plan("created") + "\n")
        self.chmod(stores, 0o600)  # listable, but no entry in it can be opened
        self.refused(self.fx.args(), tool.EXIT_UNREADABLE, "unreadable store")
        self._restore_modes()
        self._chmods.clear()
        self.chmod(self.fx.assistants, 0o600)
        self.refused(self.fx.args(), tool.EXIT_UNREADABLE, "unreadable store")

    def test_a_malformed_count_file_exits_4_with_one_line(self):
        good = json.loads(self._counts("source.json").read_text())
        cases = {"no homes": ("homes", None), "no gateway": ("gateway", None), "null gateway": ("gateway", "null"),
                 "homes list": ("homes", []), "home not object": ("homes", {"izzie": 1}),
                 "tool list": ("tool", []), "format text": ("format", "1"), "format bool": ("format", True),
                 "no tables": ("gateway", {"devices": {}})}
        for name, (key, value) in cases.items():
            with self.subTest(name):
                data = dict(good)
                if value is None:
                    del data[key]
                else:
                    data[key] = None if value == "null" else value
                bad = self.write("bad.json", data)
                self.refused(["--verify-against", str(bad), "--counts", str(bad)], tool.EXIT_UNREADABLE,
                             "unreadable count file")
        bad = self.write("bad.json", [])
        self.refused(["--verify-against", str(bad), "--counts", str(bad)], tool.EXIT_UNREADABLE, "count file")

    def _wal(self):
        db = self.fx.gateway / "devices.sqlite3"
        conn = sqlite3.connect(str(db), isolation_level=None)
        conn.execute("PRAGMA journal_mode=WAL")
        conn.execute("PRAGMA wal_autocheckpoint=0")
        return db, conn

    def test_a_wal_database_read_creates_no_wal_or_shm(self):
        db, conn = self._wal()
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        conn.close()
        for suffix in ("-wal", "-shm"):
            Path(str(db) + suffix).unlink(missing_ok=True)
        before = db_files(self.fx.gateway)
        self.assertEqual(list(before), ["devices.sqlite3"])
        report, _ = self.dry()
        self.assertEqual(report["gateway"]["devices"]["tables"], {"devices": 3, "okg_switch": 1})
        self.assertEqual(db_files(self.fx.gateway), before)

    def test_a_commit_only_in_the_wal_is_refused_and_no_file_changes(self):
        _, conn = self._wal()
        self.addCleanup(conn.close)
        conn.execute("INSERT INTO devices VALUES ('d')")  # committed, not checkpointed
        before = db_files(self.fx.gateway)
        self.assertEqual(sorted(before), ["devices.sqlite3", "devices.sqlite3-shm", "devices.sqlite3-wal"])
        self.assertTrue(before["devices.sqlite3-wal"][0])
        self.refused(self.fx.args(), tool.EXIT_LOCKED, "devices.sqlite3-wal holds writes")
        self.assertEqual(db_files(self.fx.gateway), before)

    def test_a_stopped_wal_database_is_counted_and_its_files_left_byte_identical(self):
        db, conn = self._wal()
        conn.execute("INSERT INTO devices VALUES ('d')")
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        held = Path(self._tmp.name) / "held"
        held.mkdir()
        for name in ("devices.sqlite3", "devices.sqlite3-wal", "devices.sqlite3-shm"):
            shutil.copy2(str(self.fx.gateway / name), str(held / name))
        conn.close()  # the writer stops; its -wal and -shm stay, as after a crash
        for name in ("devices.sqlite3", "devices.sqlite3-wal", "devices.sqlite3-shm"):
            shutil.copy2(str(held / name), str(self.fx.gateway / name))
        before = db_files(self.fx.gateway)
        self.assertEqual(sorted(before), ["devices.sqlite3", "devices.sqlite3-shm", "devices.sqlite3-wal"])
        report, _ = self.dry()
        self.assertEqual(report["gateway"]["devices"]["tables"], {"devices": 4, "okg_switch": 1})
        self.assertEqual(db_files(self.fx.gateway), before)  # a `?mode=ro` read rewrites the -shm


def channels_db(data):
    """telegram/channels.sqlite in the ta data dir, two rows, rollback journal."""
    (data / "telegram").mkdir()
    conn = sqlite3.connect(str(data / "telegram" / "channels.sqlite"))
    conn.executescript("CREATE TABLE channels (id TEXT); INSERT INTO channels VALUES ('a'), ('b');")
    conn.commit()
    conn.close()


class DataDirLinksAndTypes(Base):
    """#14732 last round: data_dir in the snapshot's shape, every link refused, wrong types refused."""

    def refused(self, code, needle):
        got, out, err = run(self.fx.args(), self.fx.home)
        self.assertEqual((got, out), (code, ""), err)
        self.assertIn(needle, err)
        self.assertEqual(len(err.splitlines()), 1, err)
        for name in THREAD_NAMES:
            self.assertNotIn(name, err)

    def snapshot(self, report):
        """counts.json as backup/counts.rs `build` writes it for the fixture's data (6ebcb9fdc0)."""
        data_dir = {"private-profiles": {"present": True, "files": 1, "bytes": 10},
                    "okf-index-state": {"present": True, "files": 1, "bytes": 4},
                    "telegram/channels.sqlite": {"present": True, "tables": {"channels": 2}}}
        path = Path(self._tmp.name) / "counts.json"
        path.write_text(json.dumps({
            "tool": "ta-backup-snapshot", "format": 1, "mode": "snapshot", "snapshot": "20261230T000000Z",
            "never_copy": [], "never_scanned": ["~/Downloads"], "homes": report["homes"],
            "data_dir": data_dir, "excluded_found": {},
            "gateway": {"devices": report["gateway"]["devices"], "other_files": {"files": 1, "bytes": 4}}}))
        return path

    def verify(self, snapshot):
        code, out, err = run(self.fx.args("--verify-against", str(snapshot)), self.fx.home)
        return code, json.loads(out)["differences"], err

    def test_a_snapshot_shaped_count_file_matches_and_a_lost_data_dir_entry_does_not(self):
        channels_db(self.fx.data)
        snapshot = self.snapshot(self.dry()[0])
        code, differences, err = self.verify(snapshot)
        self.assertEqual((code, differences), (0, []), err)
        (self.fx.data / "private-profiles" / "izzie.json").unlink()
        code, differences, err = self.verify(snapshot)
        self.assertEqual((code, differences), (tool.EXIT_MISMATCH, [
            {"key": "data_dir.private-profiles.bytes", "source": 10, "target": 0},
            {"key": "data_dir.private-profiles.files", "source": 1, "target": 0}]), err)
        shutil.rmtree(str(self.fx.data / "telegram"))
        code, differences, err = self.verify(snapshot)
        self.assertIn({"key": "data_dir.telegram/channels.sqlite.present", "source": True, "target": False},
                      differences)

    def test_two_dry_runs_carry_data_dir(self):
        report, _ = self.dry()
        self.assertEqual(report["data_dir"], {"private-profiles": {"present": True, "files": 1, "bytes": 10},
                                              "okf-index-state": {"present": True, "files": 1, "bytes": 4},
                                              "telegram/channels.sqlite": {"present": False}})
        self.assertEqual(report["data_dir_excluded_found"], {"chat-token": 1, "in-flight": 1})
        source = self._counts("source.json")
        (self.fx.data / "okf-index-state").unlink()
        code, out, err = run(["--verify-against", str(source), "--counts", str(self._counts("t.json"))],
                             self.fx.home)
        self.assertEqual(code, tool.EXIT_MISMATCH, err)
        self.assertIn({"key": "data_dir.okf-index-state.present", "source": True, "target": False},
                      json.loads(out)["differences"])

    def test_a_link_anywhere_in_the_walk_is_refused(self):
        stores = self.fx.assistants / "izzie" / "stores"
        gone = Path(self._tmp.name) / "gone"
        cases = (("store folder", stores / "contacts", self.fx.home, "contacts is a symbolic link"),
                 ("folder in threads", self.fx.threads / "linked-dir", gone, "threads holds a symbolic link"),
                 ("file in a store", stores / "contacts" / "c2.jsonl", gone, "contacts holds a symbolic link"),
                 ("file in a home", self.fx.assistants / "izzie" / "notes.md", gone, "notes.md is a symbolic link"),
                 ("data dir entry", self.fx.data / "private-profiles" / "p.json", gone,
                  "private-profiles holds a symbolic link"),
                 ("gateway file", self.fx.gateway / "extra.json", gone, "extra.json is a symbolic link"))
        for name, link, target, needle in cases:
            with self.subTest(name):
                moved = None
                if link.is_dir() and not link.is_symlink():
                    moved = link.with_name(link.name + ".moved")
                    link.rename(moved)
                link.symlink_to(target, target_is_directory=target.is_dir())
                try:
                    self.refused(tool.EXIT_UNREADABLE, needle)
                finally:
                    link.unlink()
                    if moved is not None:
                        moved.rename(link)

    def test_a_wrong_file_type_at_an_expected_path_is_refused(self):
        stores = self.fx.assistants / "izzie" / "stores"
        plans = stores / "plans.jsonl"
        plans.unlink()
        plans.mkdir()
        self.refused(tool.EXIT_UNREADABLE, "plans.jsonl is not a regular file")
        plans.rmdir()
        for name, path in (("threads as a file", self.fx.assistants / "dot" / "stores" / "threads"),
                           ("runtime as a file", None)):
            with self.subTest(name):
                if path is None:
                    shutil.rmtree(str(self.fx.gateway / "runtime"))
                    path = self.fx.gateway / "runtime"
                path.write_text("x")
                self.refused(tool.EXIT_UNREADABLE, "is not a directory")
                path.unlink()
        fifo = stores / "contacts" / "pipe"
        os.mkfifo(str(fifo))
        self.refused(tool.EXIT_UNREADABLE, "contacts holds a socket, FIFO or device file")
        fifo.unlink()
        db = self.fx.gateway / "devices.sqlite3"
        db.unlink()
        db.mkdir()
        self.refused(tool.EXIT_UNREADABLE, "not a SQLite database file")


def tree(root):
    """{relative path: (size, mtime_ns)} for every file and directory under `root`."""
    out = {}
    for here, dirs, files in os.walk(root):
        for name in dirs + files:
            path = Path(here) / name
            st = path.lstat()
            out[str(path.relative_to(root))] = (st.st_size, st.st_mtime_ns)
    return out


class OwnerConditions(Base):
    """The conditions on the count tool, one test each."""

    def test_unsafe_kinds_count_as_other(self):
        for kind, want in (("created", "created"), ("a.b-c_9", "a.b-c_9"), ("k" * 40, "k" * 40),
                           ("k" * 41, "other"), ("fired; rm", "other"), ("", "other"), ("ü", "other")):
            self.assertEqual(counts._kind_of(plan(kind).encode()), want, kind)

    def test_bad_lines_are_counted_and_never_echoed(self):
        report, err = self.dry()
        self.assertEqual(report["homes"]["izzie"]["plans"]["bad"], 2)
        boom = ValueError("Expecting value: " + BAD_LINE)
        with mock.patch.object(tool.json, "loads", side_effect=boom):
            code, out, err2 = run(self.fx.args(), self.fx.home)
        self.assertEqual(code, 0, err2)
        self.assertEqual(json.loads(out)["homes"]["izzie"]["plans"]["bad"], 8)
        for text in (out, err, err2):
            self.assertNotIn("BAD-PLAN-LINE-SECRET", text)

    def test_owner_token_is_stat_only(self):
        stats, opened = [], []
        real_stat, real_os_open, real_open = os.stat, os.open, builtins.open
        with mock.patch.object(tool.os, "stat", lambda p, *a, **k: stats.append(str(p)) or real_stat(p, *a, **k)), \
                mock.patch.object(tool.os, "open", lambda p, *a, **k: opened.append(str(p)) or real_os_open(p, *a, **k)), \
                mock.patch("builtins.open", lambda p, *a, **k: opened.append(str(p)) or real_open(p, *a, **k)):
            self.dry()
        self.assertIn(str(self.fx.token), stats)
        self.assertNotIn(str(self.fx.token), opened)

    def test_sqlite_is_read_only_and_runs_only_count_selects(self):
        conn = sqlite3.connect(str(self.fx.gateway / "devices.sqlite3"))
        conn.execute('CREATE TABLE "we""ird" (x)')
        conn.execute('INSERT INTO "we""ird" VALUES (1), (2)')
        conn.commit()
        conn.close()
        statements, uris = [], []
        real_connect = sqlite3.connect

        def traced(database, *a, **k):
            uris.append((database, k.get("uri")))
            c = real_connect(database, *a, **k)
            c.set_trace_callback(statements.append)
            return c

        with mock.patch.object(counts.sqlite3, "connect", traced):
            report, _ = self.dry()
        self.assertEqual(report["gateway"]["devices"]["tables"], {"devices": 3, "okg_switch": 1, 'we"ird': 2})
        (uri, as_uri), = uris
        self.assertTrue(uri.startswith("file:") and uri.endswith("?mode=ro") and as_uri, uri)
        selects = [s for s in statements if s.lstrip().upper().startswith("SELECT")]
        self.assertEqual(selects[0], counts.TABLES_SQL)
        self.assertEqual(selects[1:], ['SELECT COUNT(*) FROM "devices"', 'SELECT COUNT(*) FROM "okg_switch"',
                                       'SELECT COUNT(*) FROM "we""ird"'])
        self.assertEqual(set(statements) - set(selects), {"BEGIN", "COMMIT"})

    def test_output_holds_no_thread_names_or_unasked_paths(self):
        code, out, err = run([], self.fx.home)
        self.assertEqual(code, 0, err)
        for name in THREAD_NAMES:
            self.assertNotIn(name, out + err)
        self.assertNotIn(str(self.fx.home), out)
        report, _ = self.dry()
        self.assertEqual(report["inputs"], {"assistants_dir": str(self.fx.assistants),
                                            "data_dir": "default", "gateway_dir": str(self.fx.gateway)})

    @unittest.skipIf(os.geteuid() == 0, "root lists a mode-0000 directory")
    def test_an_error_inside_threads_names_no_thread_file(self):
        self.chmod(self.fx.threads / THREAD_NAMES[1], 0o000)
        code, out, err = run(self.fx.args(), self.fx.home)
        self.assertEqual(code, tool.EXIT_UNREADABLE, err)
        self.assertIn(str(self.fx.threads), err)
        for name in THREAD_NAMES:
            self.assertNotIn(name, err)

    def test_only_the_output_file_is_written(self):
        root = Path(self._tmp.name)
        output = root / "counts" / "source.json"
        output.parent.mkdir()
        before = tree(root)
        code, out, err = run(self.fx.args("--output", str(output)), self.fx.home)
        self.assertEqual((code, out), (0, ""), err)
        after = tree(root)
        changed = {k for k in set(before) | set(after) if before.get(k) != after.get(k)}
        self.assertEqual(changed, {"counts", "counts/source.json"})

    def test_output_inside_an_input_root_is_refused(self):
        for target in (self.fx.assistants / "counts.json", self.fx.gateway / "runtime" / "c.json"):
            code, _, err = run(self.fx.args("--output", str(target)), self.fx.home)
            self.assertEqual(code, tool.EXIT_USAGE, err)
            self.assertIn("--output is inside", err)
            self.assertFalse(target.exists())


if __name__ == "__main__":
    unittest.main()
