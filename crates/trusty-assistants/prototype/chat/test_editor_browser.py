"""The larger message editor and the per-thread drafts, in headless Chrome (#12453).

Why: a tap on the message field opens a larger centred editor, and no text,
caret or attachment may be lost by opening, closing, resizing or switching.
What: drives the real page on the mock server through ``run_probe`` at 1000 px
and at 390 px, with a 508 px high frame standing in for an open phone keyboard.
Limits: no real touch keyboard, so the ``visualViewport`` path is checked by a
resize only. The page has no dictation of its own; the ``spoken`` check covers
words that a system keyboard inserts.
Run: ``python3 -m unittest -v test_editor_browser`` from this directory.
"""

from __future__ import annotations

import unittest
from typing import Any

from test_layout import chrome
from test_stop_browser import PROBE_HEAD, run_probe

EDITOR = PROBE_HEAD + r"""
const F = () => document.getElementById("f");
const size = async (w, h) => { F().style.width = w + "px"; F().style.height = h + "px"; await sleep(250); };
const rect = (id) => { const r = $(id).getBoundingClientRect(); return { l: r.left, t: r.top, r: r.right, b: r.bottom, w: r.width, h: r.height }; };
const seen = () => ({ open: $("compose").className === "editor", text: $("text").value, sel: [$("text").selectionStart, $("text").selectionEnd],
  chips: $("pending").children.length, focus: D().activeElement && D().activeElement.id });
const shot = () => ({ ...seen(), vw: W().innerWidth, vh: W().innerHeight, form: rect("compose"), box: rect("compose-box"), field: rect("text"), send: rect("send"), attach: rect("attach-btn"), close: rect("editor-close") });
const open = async () => { $("text").focus(); $("text").click(); await sleep(250); };
const key = (k, x) => { const e = new (W().KeyboardEvent)("keydown", { key: k, bubbles: true, cancelable: true, ...x }); $("text").dispatchEvent(e); return e.defaultPrevented; };
const pick = (name, body) => { const dt = new (W().DataTransfer)(); dt.items.add(new (W().File)([body], name)); $("file").files = dt.files; $("file").onchange(); };
const idle = () => !D().querySelector(".chip.preparing"); // #14350: a file is a "preparing" chip until it is uploaded
const attach = async (name, body = "x") => { const n = $("pending").children.length; pick(name, body); await until("chip", () => idle() && $("pending").children.length > n); };
const photo = () => { const c = document.createElement("canvas"); c.width = 60; c.height = 40; c.getContext("2d").fillRect(0, 0, 30, 40); return new Promise((r) => c.toBlob(r, "image/jpeg")); };
const names = () => [...$("pending").children].map((c) => c.firstChild.textContent);
finish(async () => {
  await ready();
  $("text").focus(); await sleep(50); out.focus_only = seen();
  $("text").value = "Synthetic draft text"; $("text").setSelectionRange(3, 9); await attach("one.txt");
  out.before = seen(); out.events_before = rect("events");
  out.sizes = {};
  const both = async (name, w, h) => { await size(w, h); const closed = rect("compose-box"); await open(); out.sizes[name] = { closed, open: rect("compose"), inner: rect("compose-box"), vw: w }; key("Escape"); };
  await both("phone", 390, 844); await both("small", 320, 568); await both("tablet", 820, 1180); await both("laptop", 1280, 800); await both("wide", 2560, 1200); await size(1000, 900);
  await open(); out.desktop = shot(); out.events_open = rect("events");
  out.modal = { role: $("compose").getAttribute("role"), events_inert: $("events").inert };
  await size(390, 844); out.phone = shot();
  await size(390, 508); out.keyboard = shot();
  await size(844, 260); out.landscape = shot();
  await size(1000, 900);
  key("Escape"); out.escape = seen(); out.inert_after = $("events").inert;
  await open(); $("editor-scrim").click(); out.scrim = seen();
  await open(); $("editor-close").click(); out.button = seen();
  // #14350: a picture is converted under the open editor; its text stays, and a refusal shows there too.
  const jpeg = await photo();
  await open(); pick("photo.jpeg", jpeg);
  out.preparing = { ...seen(), send: $("send").disabled, names: names() }; key("Enter"); out.enter_early = { ...seen(), turns: thread().querySelectorAll(".ev").length };
  await until("the photo", idle); out.photo = { ...seen(), send: $("send").disabled, names: names() };
  $("pending").children[1].querySelector("button").click(); out.photo_removed = seen();
  pick("broken.jpg", "x"); await until("the refusal", () => $("editor-note").textContent);
  out.refused = { ...seen(), note: $("editor-note").textContent, h: rect("editor-note").h, inside: rect("editor-note").b <= rect("compose").b, log: [...D().querySelectorAll(".ev.fail")].map((e) => e.textContent) };
  key("Escape"); out.refused_closed = $("editor-note").textContent; D().querySelectorAll(".ev.fail").forEach((e) => e.remove());
  // Words a system keyboard dictates arrive as input events and wait.
  for (const w of [" and", " dictated words"]) { $("text").value += w; $("text").dispatchEvent(new (W().InputEvent)("input", { inputType: "insertDictationResult", data: w, bubbles: true })); }
  await sleep(1800); out.spoken = { ...seen(), turns: thread().querySelectorAll(".ev").length };
  // A refused send gives everything back; Shift+Enter stays a new line and Enter sends.
  await open();
  const real = W().fetch; W().fetch = async (u, o) => /chat\/turn$/.test(u) ? new Response('{"error":"down"}', { status: 503 }) : real(u, o);
  out.shift_enter_taken = key("Enter", { shiftKey: true });
  key("Enter"); out.sending = seen();
  await until("the text to return", () => $("text").value); out.failed = seen();
  W().fetch = real;
  // Each thread keeps its own.
  await open(); key("Enter"); await until("a turn", () => replies().length === 1 && !$("send").disabled); out.sent = seen();
  const first = $("thread-title").textContent;
  $("text").value = "for thread one"; $("text").setSelectionRange(4, 10); await attach("two.jpeg", jpeg);
  const old = thread().textContent; $("new-btn").click(); await until("a new thread", () => thread().textContent !== old && !$("send").disabled); out.other = seen();
  $("text").value = "for thread two";
  $("menu-btn").click(); await until("the list", () => D().querySelectorAll("#threads-list .trow").length >= 2 || D().querySelectorAll("[data-thread-id]").length >= 2);
  const row = [...D().querySelectorAll("[data-thread-id]")].find((r) => !r.disabled && r.textContent.includes(first));
  row.click(); await until("thread one", () => replies().length === 1 && !$("send").disabled); out.back = { ...seen(), names: names() };
});
</script></body></html>"""


@unittest.skipUnless(chrome(), "Chrome is not installed")
class EditorTests(unittest.TestCase):
    got: dict[str, Any]

    @classmethod
    def setUpClass(cls) -> None:
        cls.got, _ = run_probe(EDITOR, live=False)
        assert "error" not in cls.got, cls.got["error"]

    def test_a_click_opens_it_and_focus_alone_does_not(self) -> None:
        self.assertFalse(self.got["focus_only"]["open"])
        self.assertTrue(self.got["desktop"]["open"])
        self.assertEqual(self.got["modal"], {"role": "dialog", "events_inert": True})
        self.assertEqual(self.got["events_open"], self.got["events_before"], "the transcript keeps its place")

    def test_it_is_centred_with_every_control_on_screen(self) -> None:
        for name in ("desktop", "phone", "keyboard", "landscape"):
            s = self.got[name]
            with self.subTest(name):
                f = s["form"]
                self.assertAlmostEqual((f["l"] + f["r"]) / 2, s["vw"] / 2, delta=1)
                self.assertAlmostEqual((f["t"] + f["b"]) / 2, s["vh"] / 2, delta=1)
                self.assertGreaterEqual(s["field"]["h"], 20 if name == "landscape" else 120)
                for part in ("field", "send", "attach", "close"):
                    self.assertGreaterEqual(s[part]["t"], 0)
                    self.assertLessEqual(s[part]["b"], s["vh"], part)
                    self.assertLessEqual(s[part]["r"], s["vw"], part)

    def test_the_open_editor_is_larger_than_the_closed_box_at_every_size(self) -> None:
        for name, s in self.got["sizes"].items():
            with self.subTest(name):
                self.assertGreater(s["open"]["w"], s["closed"]["w"])
                self.assertGreaterEqual(s["inner"]["w"], s["closed"]["w"] - 4)
                self.assertGreater(s["open"]["h"], s["closed"]["h"] * 1.8)
                self.assertGreaterEqual(s["open"]["l"], 0)
                self.assertLessEqual(s["open"]["r"], s["vw"])

    def test_no_way_of_closing_loses_text_selection_or_files(self) -> None:
        want = {k: self.got["before"][k] for k in ("text", "sel", "chips")}
        self.assertEqual(want, {"text": "Synthetic draft text", "sel": [3, 9], "chips": 1})
        for name in ("desktop", "phone", "keyboard", "landscape", "escape", "scrim", "button"):
            self.assertEqual({k: self.got[name][k] for k in want}, want, name)
        for name in ("escape", "scrim", "button"):
            self.assertEqual((self.got[name]["open"], self.got[name]["focus"]), (False, "text"), name)
        self.assertFalse(self.got["inert_after"])

    def test_a_photo_is_converted_under_the_open_editor_and_send_waits(self) -> None:
        text = "Synthetic draft text"
        p, early, done = self.got["preparing"], self.got["enter_early"], self.got["photo"]
        self.assertEqual((p["open"], p["text"], p["send"], p["chips"]), (True, text, True, 2))
        self.assertTrue(p["names"][1].startswith("preparing: photo.jpeg"), p["names"])
        self.assertEqual((early["open"], early["text"], early["turns"]), (True, text, 0), "Enter sent before the photo was ready")
        self.assertEqual((done["open"], done["text"], done["send"], done["chips"]), (True, text, False, 2))
        self.assertTrue(done["names"][1].startswith("file: photo.jpg"), done["names"])
        self.assertEqual(self.got["photo_removed"]["chips"], 1)

    def test_a_refused_photo_is_named_in_the_open_editor(self) -> None:
        r = self.got["refused"]
        self.assertIn("broken.jpg is damaged or not an image", r["note"])
        self.assertEqual(r["log"], [r["note"]], "the transcript holds the same note")
        self.assertEqual((r["open"], r["inside"], r["chips"]), (True, True, 1))
        self.assertGreater(r["h"], 0)
        self.assertEqual(self.got["refused_closed"], "")

    def test_dictated_input_waits_for_send(self) -> None:
        self.assertEqual(self.got["spoken"]["text"], "Synthetic draft text and dictated words")
        self.assertEqual(self.got["spoken"]["turns"], 0)

    def test_send_closes_it_and_a_failed_send_returns_the_draft(self) -> None:
        self.assertFalse(self.got["shift_enter_taken"])
        self.assertEqual((self.got["sending"]["open"], self.got["sending"]["text"]), (False, ""))
        self.assertEqual((self.got["failed"]["text"], self.got["failed"]["chips"]), ("Synthetic draft text and dictated words", 1))
        self.assertEqual((self.got["sent"]["open"], self.got["sent"]["text"], self.got["sent"]["chips"]), (False, "", 0))

    def test_each_thread_keeps_its_own_draft(self) -> None:
        self.assertEqual((self.got["other"]["text"], self.got["other"]["chips"]), ("", 0))
        back = self.got["back"]
        self.assertEqual((back["text"], back["sel"], back["chips"]), ("for thread one", [4, 10], 1))
        self.assertTrue(back["names"][0].startswith("file: two.jpg"), "the converted photo stays in its thread's draft")


if __name__ == "__main__":
    unittest.main(verbosity=2)
