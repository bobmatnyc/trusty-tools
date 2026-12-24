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
  out.sent_title = find(evs()[0], (x) => x.className === "bubble").title; // 5. checked below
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
  // 4. A named tool step, a delegation and a handoff, streamed and then saved.
  const stepsOf = (f) => f.children[1].children.map((li) => li.textContent);
  byId.text.value = "third"; byId.compose.onsubmit({ preventDefault() {} }); await tick();
  const es4 = sources[sources.length - 1], fold4 = fold(evs().pop());
  fire(es4, "tool", { state: "running", name: "search_docs" });
  out.named_running = stepsOf(fold4);
  fire(es4, "tool", { state: "done", ms: 2000 });
  const fireIf = (es, k, d) => { if (es.l[k]) fire(es, k, d); }; // an unheard event is dropped, as in a browser
  fireIf(es4, "delegation", { agent: "research", text: "find the plan" });
  fireIf(es4, "handoff", { target: "qa" });
  fire(es4, "chunk", { text: "Handed on." }); fire(es4, "done", {}); await tick();
  out.live_steps = { steps: stepsOf(fold4), activity: fold4.children[0].dataset.activity };
  const SAVED = { id: "thr_saved", assistant: "uat", name: "Saved", project: "notes", project_source: "root", parent: null, updated: 9,
    turns: [{ turn_id: "turn_s", text: "saved question", at: 1764864000, attachments: [], reply: "Done.", viz: null, state: "done",
      work: [{ kind: "tool", name: "read_file", ms: 1000 }, { kind: "tool", ms: 1000 }, { kind: "delegation", agent: "qa", text: "check it" }, { kind: "handoff" },
        { kind: "tool", name: "host.example.com", failed: true }, { kind: "tool", name: "gmail_read", state: "running" }],
      result: "Done.", worked_ms: 3000, files: [] }] };
  const LIST = { threads: [{ id: "thr_saved", assistant: "uat", name: "Saved", project: "notes", parent: null, updated: 9, turn_count: 1 }], assistants: ["uat"] };
  global.fetch = async (url, opts) => {
    if (url.startsWith("/api/threads")) return { ok: true, status: 200, json: async () => LIST };
    if (/\/threads\/thr_saved$/.test(url)) return { ok: true, status: 200, json: async () => SAVED };
    return realFetch(url, opts);
  };
  byId["menu-btn"].onclick(); await tick();
  find(byId["threads-list"], (x) => x.dataset && x.dataset.threadId === "thr_saved").onclick(); await tick();
  global.fetch = realFetch;
  const fold5 = fold(evs().pop());
  out.saved_steps = { steps: stepsOf(fold5), activity: fold5.children[0].dataset.activity };
  // 5. The owner's message says when it was submitted: a saved turn from its "at", a sent one from the send.
  const ownBubble = (e) => find(e, (x) => x.className === "bubble");
  const saved5 = ownBubble(evs()[0]);
  out.submitted = { saved: saved5.title, described: saved5.attrs["aria-description"],
    want: "Submitted " + new Date(1764864000 * 1000).toLocaleString() };
  // 6. A send the server refuses puts its text and attachments back into the message box.
  byId.file.files = [{ name: "a.md", size: 3 }]; byId.file.onchange(); await tick();
  global.fetch = async (url, opts) => /chat\/turn$/.test(url)
    ? { ok: false, status: 503, json: async () => ({ error: "backend down" }) } : realFetch(url, opts);
  byId.text.value = "lost words"; byId.compose.onsubmit({ preventDefault() {} });
  out.cleared = { text: byId.text.value, chips: byId.pending.children.length };
  await tick();
  global.fetch = realFetch;
  out.restored = { text: byId.text.value, chips: byId.pending.children.length, send: byId.send.disabled,
    note: thread().children.filter((n) => /\bfail\b/.test(n.className)).map((n) => n.textContent).pop() };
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

    def test_tool_steps_carry_their_names_and_delegations_are_steps(self) -> None:
        self.assertEqual(self.got["named_running"], ["Searching documents \u00b7 running (content hidden)"])
        live = self.got["live_steps"]
        self.assertEqual(len(live["steps"]), 3, live)
        self.assertEqual(live["steps"], ["Searching documents \u00b7 done \u00b7 2s",
                                         "Delegating work \u00b7 done \u00b7 to research \u00b7 find the plan",
                                         "Delegating work \u00b7 done \u00b7 to qa"])
        self.assertEqual(live["activity"], "1 tool call \u00b7 2 delegations")
        self.assertEqual(self.got["saved_steps"], {
            "steps": ["Reading a document \u00b7 done \u00b7 1s", "Using a tool \u00b7 done \u00b7 1s",
                      "Delegating work \u00b7 done \u00b7 to qa \u00b7 check it", "Delegating work \u00b7 done",
                      "Using a tool \u00b7 failed", "Reading mail \u00b7 ended"],
            "activity": "4 tool calls \u00b7 2 delegations"})

    def test_the_owner_message_says_when_it_was_submitted(self) -> None:
        sub = self.got["submitted"]
        self.assertEqual((sub.get("saved"), sub.get("described")), (sub["want"], sub["want"]))
        self.assertRegex(self.got.get("sent_title") or "", r"^Submitted \S")

    def test_a_failed_send_puts_text_and_attachments_back(self) -> None:
        self.assertEqual(self.got["cleared"], {"text": "", "chips": 0}, "the box empties while the turn is sent")
        self.assertEqual(self.got["restored"], {"text": "lost words", "chips": 1, "send": False,
                                                "note": "send failed: 503 backend down"})


class ActionRowRuleTests(unittest.TestCase):
    """#12453: a reply's action buttons show only on hover or focus within the reply; #13112: its time always shows."""

    page = PAGE.read_text(encoding="utf-8")

    def test_the_buttons_are_hidden_until_hover_or_focus(self) -> None:
        self.assertIn("opacity: 0", css_rule(self.page, ".ev.assistant .actions .act-btn"))
        self.assertIn("opacity: 1", css_rule(self.page, ".ev.assistant:focus-within .actions .act-btn"))
        self.assertRegex(self.page, r"@media \(hover: hover\) \{ \.ev\.assistant:hover \.actions \.act-btn \{ opacity: 1;")

    def test_the_reply_time_is_never_hidden(self) -> None:
        self.assertNotRegex(self.page, r"(?m)^\.ev\.assistant \.actions \{[^}]*opacity")
        self.assertNotIn("opacity", css_rule(self.page, ".act-time"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
