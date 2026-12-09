"""Page-side checks for the ta-chat live UI changes ported into source (#12453).

Why: six UI changes ran on the owner's machine as hand patches before they
were in source; each must keep working now that it is merged with the
current page.
What: runs the page's own script under Node against the stand-in DOM of
``test_threads_client.py``; fetch answers from its test-only table, and the
steps below wrap ``fetch`` to hold or fail one call. EventSource is a stub
whose listeners the test fires. ``ActionRowRuleTests`` reads the declared
CSS without a browser (the ``test_layout.RuleTests`` approach).
Skipped when ``node`` is not installed.
Run: ``python3 -m unittest -v test_live_parity_client`` from this directory.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_layout import css_rule
from test_threads_client import HARNESS as BASE_HARNESS
from test_threads_client import PAGE

STEPS = r"""
  const realFetch = global.fetch;
  const sendLabel = () => ({ busy: byId.send.attrs["aria-busy"], label: byId.send.attrs["aria-label"], title: byId.send.title });
  // 1. Send is a spinner: "Sending message" until the server takes the turn, then "Receiving reply".
  let release = null;
  global.fetch = (url, opts) => /chat\/turn$/.test(url)
    ? new Promise((r) => { release = () => r(realFetch(url, opts)); }) : realFetch(url, opts);
  byId.text.value = "first"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  out.sending = sendLabel();
  release(); await tick();
  out.receiving = sendLabel();
  global.fetch = realFetch;
  fire(sources[sources.length - 1], "done", {}); await tick();
  out.idle = sendLabel();
  const thread = () => byId.events.children.find((t) => t.dataset.assistant === "uat");
  const evs = () => thread().children.filter((n) => /\bev\b/.test(n.className));
  const find = (n, f) => { let hit = null; const w = (x) => { if (!hit && f(x)) hit = x; (x.children || []).forEach(w); }; w(n); return hit; };
  // 2. A reply takes keyboard focus, which shows its action row; the owner's message does not.
  out.focus = evs().map((e) => [e.className.split(" ")[1], e.tabIndex === 0]);
  // 3. A turn with no tool step has no work fold; one with steps shows it from the first, with its counts.
  const fold = (e) => find(e, (x) => x.tagName === "details");
  out.no_fold = fold(evs().pop()) === null;
  byId.text.value = "second"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es3 = sources[sources.length - 1], fold3 = fold(evs().pop());
  out.fold_before = fold3.hidden;
  fire(es3, "tool", { state: "running" }); fire(es3, "tool", { state: "done" });
  out.fold_during = { hidden: fold3.hidden, activity: fold3.children[0].dataset.activity };
  fire(es3, "tool", { state: "running" }); fire(es3, "tool", { state: "done" });
  fire(es3, "chunk", { text: "Checked twice." }); fire(es3, "done", {}); await tick();
  const sum3 = fold3.children[0];
  out.fold_after = { shown: fold(evs().pop()) === fold3 && !fold3.hidden, activity: sum3.dataset.activity, label: sum3.attrs["aria-label"] };
"""


# The stand-in DOM, plus remove(): a node knows the parent it was appended to.
REMOVABLE = (
    "  t.append = (...xs) => xs.forEach((x) => t.children.push(typeof x === \"string\" ? text(x) : x));",
    "  t.append = (...xs) => xs.forEach((x) => { const c = typeof x === \"string\" ? text(x) : x; c.parent = p; t.children.push(c); });\n"
    "  t.remove = () => { if (t.parent) t.parent.children = t.parent.children.filter((c) => c !== p); };",
)


def parity_harness() -> str:
    marker = "  console.log(JSON.stringify(out));"
    first = BASE_HARNESS.index("  out.before = ")
    head, tail = BASE_HARNESS[:first], BASE_HARNESS[BASE_HARNESS.index(marker):]
    assert REMOVABLE[0] in head, REMOVABLE[0]
    return head.replace(*REMOVABLE) + STEPS + tail


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class LiveParityClientTests(unittest.TestCase):
    got: dict

    @classmethod
    def setUpClass(cls) -> None:
        with tempfile.TemporaryDirectory() as d:
            script = Path(d) / "harness.js"
            script.write_text(parity_harness(), encoding="utf-8")
            run = subprocess.run(["node", str(script), str(PAGE)], capture_output=True, text=True, timeout=60)
        if run.returncode != 0:
            raise AssertionError(run.stderr)
        cls.got = json.loads(run.stdout.strip().splitlines()[-1])

    def test_send_is_a_spinner_that_says_sending_then_receiving(self) -> None:
        self.assertEqual(self.got["sending"], {"busy": "true", "label": "Sending message", "title": "Sending message"})
        self.assertEqual(self.got["receiving"], {"busy": "true", "label": "Receiving reply", "title": "Receiving reply"})
        self.assertEqual(self.got["idle"], {"busy": "false", "label": "Send", "title": "Send"})

    def test_a_reply_is_focusable_so_its_hidden_action_row_is_keyboard_reachable(self) -> None:
        self.assertEqual(self.got["focus"], [["owner", False], ["assistant", True]])

    def test_the_work_fold_shows_only_when_a_tool_ran_with_its_counts(self) -> None:
        self.assertTrue(self.got["no_fold"], "a turn with no tool step keeps no fold")
        self.assertTrue(self.got["fold_before"], "the fold is hidden before the first tool step")
        self.assertEqual(self.got["fold_during"], {"hidden": False, "activity": "1 tool call"})
        a = self.got["fold_after"]
        self.assertEqual((a["shown"], a["activity"]), (True, "2 tool calls"))
        self.assertRegex(a["label"], r"^Worked for \d+s · 2 tool calls$")


class ActionRowRuleTests(unittest.TestCase):
    """#12453: a reply's action row shows only on hover or focus within the reply."""

    page = PAGE.read_text(encoding="utf-8")

    def test_the_row_is_hidden_until_hover_or_focus(self) -> None:
        self.assertIn("opacity: 0", css_rule(self.page, ".ev.assistant .actions"))
        self.assertIn("opacity: 1", css_rule(self.page, ".ev.assistant:focus-within .actions"))
        self.assertRegex(self.page, r"@media \(hover: hover\) \{ \.ev\.assistant:hover \.actions \{ opacity: 1;")


if __name__ == "__main__":
    unittest.main(verbosity=2)
