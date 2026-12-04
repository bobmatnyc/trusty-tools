"""Layout checks for the composer and the brief links drawer, in a real browser.

Why: #12594 replaces the earlier three equal thirds: the
message field spans the row, grows to 8 lines then scrolls, and the attach
icon and Send sit inside its box. The drawer must keep the draft and the chat
scroll position.
What: ``RuleTests`` checks the declared markup and CSS without a browser: one
flex box holds the attach icon, the field and Send, and the field's height is
capped at 8 lines. ``BrowserTests`` serves the page from the mock server,
loads it into three ``srcdoc`` iframes 1440 px, 820 px and 390 px wide inside
headless Chrome (a fresh temporary profile, mock keychain), and reads
``getBoundingClientRect`` for the box, the three controls and the row's
content box, at one line, three lines and twenty lines of text; it fires a
file drag and a file or text paste at the composer; in the 820 px frame it
then opens and closes the drawer over a scrolled chat with a typed draft.
At 390 px and 1440 px it opens the document picker dialog (#12595) and
checks that it fits the viewport, and that its composer button takes no
space while no root is listed.
Limits: the page's own script cannot reach the API from the iframe (opaque
origin), so the thread holds a filler block instead of turns; the Foundry
fonts do not load there (cross-origin), so text metrics use fallback fonts.
Heights come from explicit CSS, not text, so the measurement still holds.
Chrome runs with reduced motion forced, since headless virtual time does not
advance the drawer's slide transition; the drawer is measured at its end state.
Skipped when Chrome is not installed.
Run: ``python3 -m unittest -v test_layout`` from this directory.
"""

from __future__ import annotations

import html
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_assistants import MockCase  # noqa: E402

PAGE = Path(__file__).resolve().parent / "static" / "index.html"
CHROME_MAC = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
WIDTHS = {"laptop": 1440, "tablet": 820, "phone": 390}

PROBE = r"""
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const box = (el) => { const r = el.getBoundingClientRect(); return { w: r.width, h: r.height, top: r.top, bottom: r.bottom, left: r.left, right: r.right }; };
const doc = (id) => document.getElementById(id).contentDocument;
function controls(id) {
  const d = doc(id), row = d.getElementById("compose"), cs = d.defaultView.getComputedStyle(row);
  const content = row.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
  // Chrome reports text-overflow on ::placeholder as clip even when it draws the
  // ellipsis; the drawn ellipsis needs nowrap there and ellipsis on the textarea.
  const text = d.getElementById("text"), w = d.defaultView;
  const ph = w.getComputedStyle(text, "::placeholder");
  const ta = w.getComputedStyle(text);
  const parts = () => ({ box: box(d.getElementById("compose-box")), attach: box(d.getElementById("attach-btn")), field: box(text), send: box(d.getElementById("send")) });
  const type = (v) => { text.value = v; text.dispatchEvent(new w.Event("input")); };
  const one = parts();
  type("a\nb\nc"); const three = parts();
  type(Array(20).fill("line").join("\n")); const many = { ...parts(), scroll_h: text.scrollHeight, client_h: text.clientHeight, overflow_y: ta.overflowY };
  type("");
  return { inner: w.innerWidth, placeholder: { ws: ph.whiteSpace, overflow: ph.overflow, to: ta.textOverflow }, page_scroll_w: d.documentElement.scrollWidth,
    row_scroll_w: row.scrollWidth, row_client_w: row.clientWidth, content, row: box(row), one, three, many, after_clear: box(text) };
}
// #12594: a file drag lights the box; a file paste is taken, a text paste is left to the browser.
function transfer(id) {
  const d = doc(id), w = d.defaultView, cbox = d.getElementById("compose-box"), text = d.getElementById("text");
  const files = () => { const dt = new w.DataTransfer(); dt.items.add(new w.File(["x"], "a.txt", { type: "text/plain" })); return dt; };
  const drag = (kind, dt) => { const e = new w.DragEvent(kind, { dataTransfer: dt, bubbles: true, cancelable: true }); cbox.dispatchEvent(e); return e.defaultPrevented; };
  const paste = (dt) => { const e = new w.ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }); text.dispatchEvent(e); return e.defaultPrevented; };
  const textOnly = () => { const dt = new w.DataTransfer(); dt.setData("text/plain", "hello"); return dt; };
  const out = { enter_prevented: drag("dragenter", files()) };
  out.lit = cbox.classList.contains("drop");
  out.over_prevented = drag("dragover", files());
  drag("dragleave", files()); out.lit_after_leave = cbox.classList.contains("drop");
  drag("dragenter", files()); out.drop_prevented = drag("drop", files()); out.lit_after_drop = cbox.classList.contains("drop");
  out.text_drag_prevented = drag("dragover", textOnly());
  out.file_paste_prevented = paste(files());
  out.text_paste_prevented = paste(textOnly());
  return out;
}
// #12595: no root reaches the iframe (opaque origin), so the folder button stays hidden.
function docs(id) {
  const d = doc(id), w = d.defaultView, btn = d.getElementById("docs-btn"), dlg = d.getElementById("docs-dialog");
  const out = { btn: box(btn), btn_display: w.getComputedStyle(btn).display, open_before: dlg.open, inner: w.innerWidth, inner_h: w.innerHeight };
  dlg.showModal(); out.open = dlg.open; out.dialog = box(dlg); out.list = box(d.getElementById("docs-list"));
  out.attach = box(d.getElementById("docs-attach")); dlg.close(); out.closed = !dlg.open;
  return out;
}
async function drawer(id) {
  const d = doc(id), ev = d.getElementById("events"), text = d.getElementById("text");
  const filler = d.createElement("div"); filler.style.height = "3000px"; ev.append(filler);
  ev.scrollTop = 700; text.value = "half-written draft";
  const snap = () => ({ scroll: ev.scrollTop, draft: text.value, events: box(ev), drawer: box(d.getElementById("drawer")),
    status: box(d.getElementById("status")), expanded: d.getElementById("drawer-toggle").getAttribute("aria-expanded") });
  const out = { before: snap() };
  d.getElementById("drawer-toggle").click(); await sleep(700); out.open = snap();
  d.getElementById("drawer-toggle").click(); await sleep(700); out.closed = snap();
  return out;
}
addEventListener("load", async () => {
  await sleep(500);
  const out = {};
  for (const id of WIDTH_IDS) out[id] = controls(id);
  try { out.transfer = transfer("tablet"); } catch (e) { out.transfer_error = String(e); }
  try { out.docs = { phone: docs("phone"), laptop: docs("laptop") }; } catch (e) { out.docs_error = String(e); }
  try { out.drawer = await drawer("tablet"); } catch (e) { out.drawer_error = String(e); }
  document.getElementById("out").textContent = JSON.stringify(out);
});
"""


def chrome() -> str | None:
    found = os.environ.get("CHROME") or (CHROME_MAC if Path(CHROME_MAC).exists() else None)
    return found or shutil.which("google-chrome") or shutil.which("chromium")


class RuleTests(unittest.TestCase):
    """Declared-rule check; proves the intent, not the rendered size."""

    def test_one_box_holds_attach_icon_field_and_send_and_caps_the_field_at_8_lines(self) -> None:
        page = PAGE.read_text(encoding="utf-8")
        boxed = re.search(r'<div id="compose-box">(.*?)</div>', page, re.S).group(1)
        ids = re.findall(r'<(?:button|textarea)[^>]*id="([^"]+)"', boxed)
        self.assertEqual(ids, ["attach-btn", "docs-btn", "text", "send"])  # #12595: docs-btn, hidden until roots load
        attach = re.search(r'<button[^>]*id="attach-btn"[^>]*>(.*?)</button>', boxed, re.S)
        self.assertIn('aria-label="Attach file"', attach.group(0))
        self.assertTrue(attach.group(1).startswith("<svg"), "the attach control is an inline SVG icon, not a word")
        self.assertNotIn("<img", boxed)
        self.assertIn("display: flex", re.search(r"#compose-box \{([^}]*)\}", page).group(1))
        field = re.search(r"#text \{([^}]*)\}", page).group(1)
        for decl in ("flex: 1", "max-height: calc(8 * var(--compose-line) + 12px)", "overflow-y: auto", "resize: none"):
            self.assertIn(decl, field)
        self.assertIn(".drop {", page)


@unittest.skipUnless(chrome(), "Chrome is not installed")
class BrowserTests(MockCase):
    got: dict

    def setUp(self) -> None:
        super().setUp()
        with urllib.request.urlopen(self.base + "/", timeout=5) as r:
            page = r.read().decode("utf-8")
        page = page.replace("<head>", f'<head><base href="{self.base}/">', 1)
        frames = "".join(
            f'<iframe id="{k}" style="width:{w}px;height:900px;border:0" srcdoc="{html.escape(page, quote=True)}"></iframe>'
            for k, w in WIDTHS.items()
        )
        with tempfile.TemporaryDirectory() as d:
            probe = Path(d) / "probe.html"
            script = f"const WIDTH_IDS = {json.dumps(list(WIDTHS))};" + PROBE
            probe.write_text(f"<!doctype html><html><body>{frames}<pre id=out></pre><script>{script}</script></body></html>")
            run = subprocess.run(
                [chrome(), "--headless=new", "--disable-gpu", "--no-first-run", "--no-default-browser-check",
                 "--use-mock-keychain", "--force-prefers-reduced-motion", "--password-store=basic", "--disable-extensions", f"--user-data-dir={d}/profile",
                 "--window-size=2800,1000", "--virtual-time-budget=6000", "--dump-dom", probe.as_uri()],
                capture_output=True, text=True, timeout=90, check=False,
            )
        m = re.search(r'<pre id="out">([^<]*)</pre>', run.stdout)
        self.assertTrue(m and m.group(1), f"no probe output; stderr: {run.stderr[-500:]}")
        self.got = json.loads(html.unescape(m.group(1)))
        print("\nmeasured:", json.dumps({k: self.got[k] for k in WIDTHS}), file=sys.stderr)

    def test_field_spans_the_row_with_attach_and_send_inside_its_box_at_three_widths(self) -> None:
        # #12594 replaces the earlier three equal thirds.
        for name, width in WIDTHS.items():
            g = self.got[name]
            self.assertEqual(g["inner"], width, f"{name}: the frame viewport is not {width} px")
            b, a, f, s = (g["one"][k] for k in ("box", "attach", "field", "send"))
            self.assertLessEqual(abs(b["w"] - g["content"]), 1, f"{name}: the box ({b['w']}) does not span the row ({g['content']})")
            self.assertLessEqual(a["w"], 40, f"{name}: the attach icon is not compact")
            self.assertLessEqual(s["w"], 40, f"{name}: send is not compact")
            self.assertGreater(f["w"], b["w"] - 2 * 40 - 24, f"{name}: the field does not take the rest of the box")
            self.assertGreaterEqual(a["left"], b["left"], f"{name}: attach starts outside the box")
            self.assertLessEqual(a["right"], f["left"], f"{name}: attach and field overlap")
            self.assertLessEqual(f["right"], s["left"], f"{name}: field and send overlap")
            self.assertLessEqual(s["right"], b["right"], f"{name}: send ends outside the box")
            self.assertLessEqual(b["right"] - s["right"], 8, f"{name}: send is not at the box's right edge")
            self.assertLessEqual(g["row_scroll_w"], g["row_client_w"], f"{name}: the row overflows")
            self.assertLessEqual(g["page_scroll_w"], width, f"{name}: the page scrolls sideways")
            self.assertEqual(g["placeholder"], {"ws": "nowrap", "overflow": "hidden", "to": "ellipsis"}, f"{name}: the placeholder may wrap")

    def test_field_grows_with_its_text_to_8_lines_then_scrolls(self) -> None:
        line, pad = 20, 12
        for name in WIDTHS:
            g = self.got[name]
            one, three, many = g["one"]["field"]["h"], g["three"]["field"]["h"], g["many"]["field"]["h"]
            self.assertAlmostEqual(one, line + pad, delta=1, msg=f"{name}: one line")
            self.assertAlmostEqual(three, 3 * line + pad, delta=1, msg=f"{name}: three lines")
            self.assertAlmostEqual(many, 8 * line + pad, delta=1, msg=f"{name}: twenty lines are not capped at 8")
            self.assertGreater(g["many"]["scroll_h"], g["many"]["client_h"], f"{name}: the capped field does not scroll")
            self.assertEqual(g["many"]["overflow_y"], "auto")
            self.assertAlmostEqual(g["after_clear"]["h"], line + pad, delta=1, msg=f"{name}: clearing does not shrink it")
            m = g["many"]
            self.assertLessEqual(m["send"]["bottom"], m["box"]["bottom"], f"{name}: send left the grown box")
            self.assertLessEqual(m["box"]["right"] - m["send"]["right"], 8, f"{name}: send left the right edge")

    def test_file_drag_lights_the_box_and_file_paste_is_taken_but_text_paste_is_not(self) -> None:
        self.assertNotIn("transfer_error", self.got)
        t = self.got["transfer"]
        self.assertTrue(t["enter_prevented"] and t["over_prevented"] and t["drop_prevented"], t)
        self.assertTrue(t["lit"], "no drop-target state while a file is dragged")
        self.assertFalse(t["lit_after_leave"] or t["lit_after_drop"], t)
        self.assertFalse(t["text_drag_prevented"], "a text drag must keep the browser default")
        self.assertTrue(t["file_paste_prevented"], "a pasted file was left to the browser")
        self.assertFalse(t["text_paste_prevented"], "a text paste must insert the text")

    def test_document_picker_fits_the_viewport_and_its_button_hides_without_roots(self) -> None:
        self.assertNotIn("docs_error", self.got)
        for name, g in self.got["docs"].items():
            self.assertEqual(g["btn_display"], "none", f"{name}: the hidden folder button still takes space")
            self.assertEqual(g["btn"]["w"], 0, name)
            self.assertFalse(g["open_before"], f"{name}: the dialog opens on load")
            self.assertTrue(g["open"] and g["closed"], name)
            dlg = g["dialog"]
            self.assertGreater(dlg["w"], 200, f"{name}: dialog too narrow")
            self.assertGreaterEqual(dlg["left"], 0, name)
            self.assertLessEqual(dlg["right"], g["inner"], f"{name}: dialog wider than the viewport")
            self.assertLessEqual(dlg["bottom"], g["inner_h"], f"{name}: dialog taller than the viewport")
            self.assertGreater(g["attach"]["w"], 0, f"{name}: no Attach button in the dialog")

    def test_drawer_slides_between_history_and_composer_and_keeps_draft_and_scroll(self) -> None:
        self.assertNotIn("drawer_error", self.got)
        g = self.got["drawer"]
        for step in ("open", "closed"):
            self.assertEqual(g[step]["draft"], "half-written draft", step)
            self.assertEqual(g[step]["scroll"], g["before"]["scroll"], step)
        self.assertEqual(g["before"]["scroll"], 700)
        self.assertEqual((g["open"]["expanded"], g["closed"]["expanded"]), ("true", "false"))
        opened = g["open"]
        self.assertGreater(opened["drawer"]["h"], 40, "drawer did not open")
        self.assertGreater(opened["events"]["h"], 100, "the history is still on screen: not modal")
        self.assertGreaterEqual(opened["drawer"]["top"], opened["events"]["bottom"] - 1)
        self.assertLessEqual(opened["drawer"]["bottom"], opened["status"]["top"] + 1)
        self.assertEqual(g["closed"]["drawer"]["h"], 0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
