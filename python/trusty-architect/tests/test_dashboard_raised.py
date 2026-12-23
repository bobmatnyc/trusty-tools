"""Dashboard: an expanded decision's meta line shows when it arrived, "raised Dec 15 16:01" (#13565).
Runs the page's metaRow and shortDate under node with TZ=America/New_York (skipped when node is absent).
Test: tests/test_dashboard_raised.py
"""
import json
import os
import re
import shutil
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PAGE = os.path.join(ROOT, "templates/dashboard/index.html")

# Minimal DOM: el() returns a node whose children record their text, in order.
DOM = """
const SESSION = "";
function el(tag, cls, text) { return { tag: tag, cls: cls, text: text == null ? "" : String(text), kids: [], appendChild(c) { this.kids.push(c); return c; } }; }
function txt(v) { return v == null ? "" : String(v); }
function rich(tag, cls, text) { return el(tag, cls, text); }
function taskLink(it) { return it.task ? el("a", null, it.task) : null; }
const line = (it) => metaRow(it).kids.map((k) => k.text);
"""


def fn(src, name):
    m = re.search(r"\n(  function %s\(.*?\n  \}\n)" % name, src, re.S)
    assert m, name
    return m.group(1)


def run(js, tz="America/New_York"):
    r = subprocess.run(["node", "-e", js], capture_output=True, text=True, timeout=30, env=dict(os.environ, TZ=tz))
    assert r.returncode == 0, r.stderr
    return json.loads(r.stdout)


def meta_lines(items):
    src = open(PAGE, encoding="utf-8").read()
    local = re.search(r"/\* BEGIN localTime \*/(.*?)/\* END localTime \*/", src, re.S).group(1)   # the page's other time helpers
    js = local + fn(src, "utc") + fn(src, "shortDate") + fn(src, "metaRow") + DOM
    return run(js + "console.log(JSON.stringify(%s.map(line)));" % json.dumps(items))


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TestDashboardRaised(unittest.TestCase):
    def test_created_shows_raised_between_goal_and_task(self):
        it = {"session": "tm-x-04", "goal": "G01", "task": "T01", "created": "2026-12-15T21:01:04Z", "updated": "2026-12-15T22:00:00Z"}
        self.assertEqual(meta_lines([it]), [["tm-x-04", "G01", "raised Dec 15 16:01", "T01"]])

    def test_no_created_shows_no_raised_and_never_falls_back_to_updated(self):
        items = [{"session": "tm-x-04", "goal": "G01", "task": "T01", "updated": "2026-12-15T16:01:04Z"},
                 {"session": "tm-x-04", "goal": "G01", "created": "nope", "updated": "2026-12-15T16:01:04Z"},
                 {"goal": "G01", "created": None}]
        self.assertEqual(meta_lines(items), [["tm-x-04", "G01", "T01"], ["tm-x-04", "G01"], ["G01"]])

    def test_seen_signature_ignores_created(self):
        """The seen signature is unchanged by created: an item that gains it is not re-flagged."""
        src = open(PAGE, encoding="utf-8").read()
        ask = re.search(r"/\* BEGIN askKind \*/(.*?)/\* END askKind \*/", src, re.S).group(1)
        attn = re.search(r"/\* BEGIN attention \*/(.*?)/\* END attention \*/", src, re.S).group(1)
        stub = "const SEEN_ENABLED = true; const $ = () => null; const isParked = () => false; function noteFlash() {}\n" \
            "const document = { body: { classList: { toggle() {}, remove() {}, add() {} }, offsetWidth: 0 } };\n"
        body = """
        const d = { id: "D1", status: "open", kind: "question", title: "Pick", options: ["a", "b"] };
        const a = attentionUpdate({ pending: new Set() }, [d], [], true).sigs.D1;
        const b = attentionUpdate({ pending: new Set() }, [Object.assign({ created: "2026-12-15T21:01:04Z" }, d)], [], true).sigs.D1;
        console.log(JSON.stringify([a, b]));"""
        a, b = run(ask + stub + attn + body)
        self.assertEqual(a, b)


if __name__ == "__main__":
    unittest.main()
