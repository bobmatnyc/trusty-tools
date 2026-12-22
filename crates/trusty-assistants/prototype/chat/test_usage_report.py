"""Offline cost-report checks against a temporary chat server."""
import json
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

from test_assistants import A, B, MockCase


def event(uid, at="2026-12-01T03:10:00Z", thread="thr_1234567890abcdef", price=0.0075):
    return dict(id=uid, at=at, thread=thread, estimated_usd=price,
                usage=dict(input_tokens=100, output_tokens=50, cache_read_tokens=9000, cache_write_tokens=1000))


def write(root, name, *events):
    path = root / name / "stores" / "ask-usage.jsonl"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(json.dumps(e) + "\n" for e in events))
    return path


class ReportTests(MockCase):
    def setUp(self):
        super().setUp()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = self.srv.assistants_dir = Path(tmp.name)

    def fetch(self, path="/api/usage?zone=America%2FNew_York"):
        with urllib.request.urlopen(self.base + path, timeout=5) as r:
            self.assertEqual(r.headers["Cache-Control"], "no-store")
            return r.read()

    def test_period_boundaries_scope_duplicate_and_cache(self):
        write(self.root, A, event("1"), event("1"), event("2"), event("3", "2026-12-01T05:00:00Z"))
        write(self.root, B, event("1", price=None))
        write(self.root, "unlisted", event("4", price=1234))
        report = json.loads(self.fetch())
        rows = {(r["assistant"], r["day"]): r for r in report["rows"]}
        self.assertEqual(len(rows), 3)
        a = rows[A, "2026-11-30"]
        self.assertEqual((a["requests"], a["tokens"], a["nanos"]), (2, 20300, 15000000))
        self.assertEqual(rows[B, "2026-11-30"]["unpriced"], 1)
        self.assertEqual(rows[A, "2026-12-01"]["requests"], 1)
        self.assertNotIn("unlisted", report["assistants"])

    def test_missing_history_and_bad_records(self):
        path = write(self.root, A, event("1"), event("2", price=-1), event("3", at="bad"))
        with path.open("ab") as f:
            f.write(b'{"id":')
        data = json.loads(self.fetch())
        self.assertEqual(data["missing"], [B])
        self.assertEqual(data["excluded"], 3)
        self.assertEqual(len(data["rows"]), 1)
        with self.assertRaises(urllib.error.HTTPError) as cm:
            self.fetch("/api/usage?zone=unknown")
        self.assertEqual(cm.exception.code, 400)
        cm.exception.close()

    def test_nanosecond_stamp_and_lost_writes(self):
        # See #12453: rows already written carry 9 fraction digits; Python 3.9
        # fromisoformat reads at most 6. A `lost` row counts unrecorded requests.
        lost = dict(lost=2, at="2026-12-01T05:00:01.000000Z", thread="thr_1234567890abcdef")
        write(self.root, A, event("1", at="2026-12-01T05:00:00.123456789Z"), lost)
        data = json.loads(self.fetch())
        self.assertEqual(data["excluded"], 0)
        self.assertEqual([(r["day"], r["requests"]) for r in data["rows"]], [("2026-12-01", 1)])
        self.assertEqual(data["unmetered"], 2)
        self.assertIn(b"data.unmetered", self.fetch("/usage"))

    def test_thread_name_scoped_and_no_message_text(self):
        store = self.srv.assistant(A).threads
        tid = store.create()["id"]
        store.add_turn(tid, "t1", "private question", [])
        store.set_name(tid, "Named thread")
        write(self.root, A, event("1", thread=tid))
        write(self.root, B, event("1", thread=tid))
        body = self.fetch()
        self.assertNotIn(b"private question", body)
        titles = {r["assistant"]: r["title"] for r in json.loads(body)["rows"]}
        self.assertEqual(titles, {A: "Named thread", B: tid})

    def test_navigation_and_empty_state(self):
        self.assertIn(b'href="/usage"', self.fetch("/"))
        self.assertIn(b'Usage costs', self.fetch("/usage"))
        self.assertEqual(json.loads(self.fetch())["rows"], [])
