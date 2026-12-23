"""Layout checks for the composer and the brief links drawer, in a real browser.

Why: #12594 replaces the earlier three equal thirds: the
message field spans the row, grows to 8 lines then scrolls, and the attach
icon and Send sit inside its box. The drawer must keep the draft and the chat
scroll position.
What: ``RuleTests`` checks the declared markup and CSS without a browser: one
flex box holds the attach icon, the field and Send, and the field's height is
capped at 8 lines. ``GutterRuleTests`` (#13125) checks the one side gutter
token, its safe-area insets and the rules that use it. ``BrowserTests`` serves the page from the mock server,
loads it into three ``srcdoc`` iframes 1440 px, 820 px and 390 px wide inside
headless Chrome (a fresh temporary profile, mock keychain), and reads
``getBoundingClientRect`` for the box, the three controls and the row's
content box, at one line, three lines and twenty lines of text; it fires a
file drag and a file or text paste at the composer; in the 820 px frame it
then opens and closes the drawer over a scrolled chat with a typed draft.
Issue 12453 adds ``reading``: at each width it measures the one-line,
borderless top bar, the More popover (open, inside the viewport, closed by
Esc with focus back on its button), the unframed 17 px answer at the column
width, the owner's grey pill, the 40 px turn gap, the action row, the
lifted pill composer and the side padding. A pending attachment chip stays by
the composer, outside More, and is on screen with More closed.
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
    compose: box(d.getElementById("compose")), expanded: d.getElementById("drawer-toggle").getAttribute("aria-expanded") });
  const out = { before: snap() };
  d.getElementById("drawer-toggle").click(); await sleep(700); out.open = snap();
  d.getElementById("drawer-toggle").click(); await sleep(700); out.closed = snap();
  return out;
}
// issue 12453: the reading layout. The API is out of reach (opaque origin), so the thread holds the
// script's own "assistant list failed" reply and an owner pill built the way addEvent builds one.
// #12453: the assistant switch heads the page in bar 1, so it is not in More.
const MORE_IDS = ["state", "mode", "conn", "build", "docs-link", "instr", "brief-chat", "brief-clips",
  "drawer-toggle", "activity", "project-btn", "status"];
function reading(id) {
  const d = doc(id), w = d.defaultView, cs = (el) => w.getComputedStyle(el), $ = (x) => d.getElementById(x);
  $("thread-title").textContent = "A thread title"; $("hdr-host").textContent = "host.example";
  const th = d.querySelector(".thread"), reply = th.querySelector(".ev.assistant"), ans = reply.querySelector(".bubble");
  const own = d.createElement("div"), ob = d.createElement("div");
  own.className = "ev owner"; ob.className = "bubble"; ob.textContent = "a question"; own.append(ob); th.prepend(own);
  const font = (el) => cs(el).fontFamily, hdr = d.querySelector("header");
  const out = { inner_h: w.innerHeight, header: box(hdr), header_border: cs(hdr).borderBottomWidth,
    // #12453 (MB183c): the assistant switch moved to bar 1, so the thread header line no longer holds it.
    header_parts: ["menu-btn", "back-btn", "thread-title", "new-btn", "more-btn"].map((x) => box($(x))),
    title: { size: cs($("thread-title")).fontSize, weight: cs($("thread-title")).fontWeight },
    fonts: [$("thread-title"), $("thread-sub"), ans, ob, $("text")].map(font),
    side: parseFloat(cs($("events")).paddingLeft), thread: box(th),
    answer: { box: box(ans), border: [cs(ans).borderTopWidth, cs(ans).borderLeftWidth], bg: cs(ans).backgroundColor, size: cs(ans).fontSize, lh: cs(ans).lineHeight },
    turn_gap: parseFloat(cs(reply).marginBottom),
    owner: { box: box(ob), radius: cs(ob).borderRadius, pad: [cs(ob).paddingTop, cs(ob).paddingLeft], border: cs(ob).borderTopWidth, size: cs(ob).fontSize },
    actions: { gap: cs(reply.querySelector(".actions")).columnGap, top: cs(reply.querySelector(".actions")).marginTop },
    compose: { box: box($("compose-box")), radius: cs($("compose-box")).borderRadius, border_top: cs($("compose")).borderTopWidth, bg: cs($("compose")).backgroundColor },
    in_more: MORE_IDS.filter((x) => $(x) && $(x).closest("#more")), more_hidden: $("more").hidden };
  // #13125: a reply's hidden copy, branch and clip buttons, built the way addAction places them before the time.
  const acts = reply.querySelector(".actions"), when = acts.querySelector(".act-time");
  const btns = [0, 1, 2].map(() => { const b = d.createElement("button"); b.className = "act-btn"; acts.insertBefore(b, when); return b; });
  out.reply_time = { time: box(when), answer: box(ans) };
  btns.forEach((b) => b.remove());
  // #12453: a chip built the way chip() builds one (attach cannot reach the API from this frame).
  const pend = $("pending"), c = d.createElement("span"); c.className = "chip"; c.textContent = "file: a.txt (3 B)"; pend.append(c);
  out.pending = { in_more: !!pend.closest("#more"), in_compose: !!pend.closest("#compose"), more_hidden: $("more").hidden,
    chip: box(c), display: cs(pend).display, pill: box($("compose-box")) };
  c.remove(); out.pending.empty_display = cs(pend).display;
  $("more-btn").click();
  out.more_open = { hidden: $("more").hidden, expanded: $("more-btn").getAttribute("aria-expanded"), box: box($("more")), inner: w.innerWidth };
  $("brief-chat").focus();
  $("brief-chat").dispatchEvent(new w.KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  out.more_esc = { hidden: $("more").hidden, expanded: $("more-btn").getAttribute("aria-expanded"), focus: d.activeElement && d.activeElement.id };
  own.remove(); $("thread-title").textContent = "";
  return out;
}
addEventListener("load", async () => {
  await sleep(500);
  const out = {};
  for (const id of WIDTH_IDS) out[id] = controls(id);
  out.reading = {};
  for (const id of WIDTH_IDS) { try { out.reading[id] = reading(id); } catch (e) { out.reading[id] = { error: String(e) }; } }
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

    def test_ipad_breakpoint_more_popover_and_no_dead_voice_controls(self) -> None:
        # issue 12453: iPad portrait gets its own spacing; the composer carries no mic or voice button.
        page = PAGE.read_text(encoding="utf-8")
        self.assertIn("@media (max-width: 820px)", page)
        self.assertIn("@media (max-width: 640px)", page)
        boxed = re.search(r'<div id="compose-box">(.*?)</div>', page, re.S).group(1)
        self.assertNotRegex(boxed.lower(), r"mic|voice|dictat")
        more = re.search(r'<button[^>]*id="more-btn"[^>]*>', page).group(0)
        self.assertIn('aria-expanded="false"', more)
        self.assertIn('aria-controls="more"', more)
        self.assertRegex(page, r'<div id="more"[^>]*\bhidden\b')
        # #12453: pending chips belong to the composer form, never the More popover.
        more_block = re.search(r'<div id="more".*?</header>', page, re.S).group(0)
        self.assertNotIn('id="pending"', more_block)
        self.assertIn('id="pending"', re.search(r'<form id="compose">.*?</form>', page, re.S).group(0))


def css_rule(page: str, selector: str) -> str:
    """The declarations of the first rule whose selector list is exactly ``selector``."""
    m = re.search(r"(?m)^" + re.escape(selector) + r" \{([^}]*)\}", page)
    assert m is not None, f"no rule for {selector}"
    return m.group(1)


class PaneRuleTests(unittest.TestCase):
    """#12453: a long thread scrolls inside its pane with an always-drawn thin indicator; the page never scrolls.

    The rendered check is ``test_pane_scroll_browser``.
    """

    page = PAGE.read_text(encoding="utf-8")

    def test_the_page_is_fixed_and_the_panes_carry_the_scroll(self) -> None:
        self.assertIn("overflow: hidden", css_rule(self.page, "html, body"))
        for pane in ("#events", "#threads-list"):
            with self.subTest(pane=pane):
                rule = css_rule(self.page, pane)
                for decl in ("flex: 1", "min-height: 0", "overflow-y: auto", "overscroll-behavior: contain"):
                    self.assertIn(decl, rule)

    def test_the_panes_draw_a_thin_scroll_indicator_in_every_engine(self) -> None:
        panes = "#events, #threads-list"
        self.assertRegex(css_rule(self.page, f"{panes.replace(', ', '::-webkit-scrollbar, ')}::-webkit-scrollbar"), r"width: \d+px")
        thumb = css_rule(self.page, f"{panes.replace(', ', '::-webkit-scrollbar-thumb, ')}::-webkit-scrollbar-thumb")
        self.assertIn("background", thumb)
        firefox = re.search(r"@supports \(-moz-appearance: none\) \{(.*?)\n\}", self.page, re.S)
        self.assertIsNotNone(firefox, "no Firefox scroll bar rule")
        self.assertIn("scrollbar-width: thin", firefox.group(1))
        self.assertIn("scrollbar-color:", firefox.group(1))


class GutterRuleTests(unittest.TestCase):
    """#13125: one side gutter, at least 24 px on a phone and 32 px on a tablet or desktop, plus the notch inset.

    The rendered check is ``BarBrowserTests`` in ``test_assistant_bar`` (320 px to 2560 px).
    """

    page = PAGE.read_text(encoding="utf-8")

    def test_the_gutter_token_grows_from_24px_to_32px_and_adds_the_safe_area_insets(self) -> None:
        m = re.search(r"--gutter: clamp\((\d+)px, ([\d.]+)vw, (\d+)px\);", self.page)
        self.assertIsNotNone(m, "no --gutter clamp() token")
        low, vw, high = int(m.group(1)), float(m.group(2)), int(m.group(3))
        self.assertGreaterEqual(low, 24, "a phone gutter under 24 px")
        self.assertEqual(high, 32, "the desktop gutter is 32 px; a wider one narrows the column")
        self.assertGreater(vw * 3.9, low, "the gutter does not grow on a 390 px phone")
        self.assertIn("--side-l: calc(var(--gutter) + env(safe-area-inset-left, 0px))", self.page)
        self.assertIn("--side-r: calc(var(--gutter) + env(safe-area-inset-right, 0px))", self.page)
        self.assertNotRegex(self.page, r"--side: \d+px", "a fixed side gutter overrides the token")

    def test_the_bars_the_transcript_the_drawer_the_composer_and_the_threads_list_share_the_gutter(self) -> None:
        self.assertEqual(self.page.count("var(--side)"), 0, "a rule still uses the old fixed --side gutter")
        for sel in ("#assistant-bar", "header", "#events", "#compose", "#drawer .inner", ".ts-bar", ".ts-tabs", "#threads-list"):
            with self.subTest(sel=sel):
                pad = re.search(r"(?:^|;)\s*padding: ([^;]*);", css_rule(self.page, sel)).group(1)
                # four values: top, right, bottom, left; only the bottom (#compose) holds spaces of its own
                self.assertEqual(pad.split()[1], "var(--side-r)", f"{sel}: padding {pad}")
                self.assertTrue(pad.endswith(" var(--side-l)"), f"{sel}: padding {pad}")
        self.assertIn("right: var(--side-r)", css_rule(self.page, "#more"))

    def test_code_blocks_and_tables_scroll_inside_themselves(self) -> None:
        for sel in (".rb-body", ".pending-block", ".viz"):
            with self.subTest(sel=sel):
                self.assertIn("overflow-x: auto", css_rule(self.page, sel))
        self.assertIn("overflow-wrap: anywhere", css_rule(self.page, ".bubble"))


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
        self.assertLessEqual(opened["drawer"]["bottom"], opened["compose"]["top"] + 1)  # issue 12453: no strip between
        self.assertEqual(g["closed"]["drawer"]["h"], 0)

    # issue 12453: the reading layout, at all three widths.
    def reading(self) -> dict:
        r = self.got["reading"]
        for name in WIDTHS:
            self.assertNotIn("error", r[name], f"{name}: {r[name].get('error')}")
        return r

    def test_top_bar_is_one_borderless_line_with_a_bold_17px_title(self) -> None:
        for name, g in self.reading().items():
            self.assertEqual(g["header_border"], "0px", f"{name}: the top bar has a border")
            self.assertLess(g["header"]["h"], 72, f"{name}: the top bar wraps")
            tops = [p["top"] for p in g["header_parts"]]
            self.assertLess(max(tops) - min(tops), 12, f"{name}: menu, back, title, new and more are not on one line")
            self.assertEqual(g["title"], {"size": "17px", "weight": "700"}, name)
            for f in g["fonts"]:
                self.assertNotRegex(f, "Mono|Chakra", f"{name}: mono or display font in the chat chrome")

    def test_more_popover_holds_the_tools_and_escape_closes_it_returning_focus(self) -> None:
        for name, g in self.reading().items():
            self.assertTrue(g["more_hidden"], f"{name}: More is open on load")
            self.assertEqual(len(g["in_more"]), 12, f"{name}: ids outside More: {g['in_more']}")
            o = g["more_open"]
            self.assertEqual((o["hidden"], o["expanded"]), (False, "true"), name)
            self.assertGreaterEqual(o["box"]["left"], 0, f"{name}: More leaves the viewport")
            self.assertLessEqual(o["box"]["right"], o["inner"], f"{name}: More leaves the viewport")
            self.assertEqual(g["more_esc"], {"hidden": True, "expanded": "false", "focus": "more-btn"}, name)

    def test_a_pending_attachment_sits_by_the_composer_and_shows_with_more_closed(self) -> None:
        # #12453: a user who attaches a file must see it.
        for name, g in self.reading().items():
            p = g["pending"]
            self.assertEqual((p["in_more"], p["in_compose"], p["more_hidden"]), (False, True, True), name)
            self.assertNotEqual(p["display"], "none", name)
            self.assertGreater(p["chip"]["h"], 0, f"{name}: the chip is not on screen")
            self.assertLessEqual(p["chip"]["bottom"], p["pill"]["top"] + 1, f"{name}: the chip is not above the pill")
            self.assertGreaterEqual(p["chip"]["left"], p["pill"]["left"] - 1, f"{name}: the chip is outside the column")
            self.assertEqual(p["empty_display"], "none", f"{name}: an empty chip row takes space")

    def test_answer_is_full_column_unframed_17px_and_the_owner_is_a_grey_pill(self) -> None:
        for name, g in self.reading().items():
            a, t = g["answer"], g["thread"]
            self.assertEqual(a["border"], ["0px", "0px"], f"{name}: the answer has a border or left bar")
            self.assertEqual(a["bg"], "rgba(0, 0, 0, 0)", f"{name}: the answer has a background")
            self.assertEqual((a["size"], a["lh"]), ("17px", "27.2px"), name)
            self.assertLessEqual(abs(a["box"]["w"] - t["w"]), 1, f"{name}: the answer is not the column width")
            o = g["owner"]
            self.assertEqual((o["radius"], o["pad"], o["border"], o["size"]), ("22px", ["14px", "22px"], "0px", "17px"), name)
            self.assertLessEqual(abs(o["box"]["right"] - t["right"]), 1, f"{name}: the owner pill is not right-aligned")
            self.assertGreaterEqual(g["turn_gap"], 40, f"{name}: turns closer than 40 px")
            self.assertEqual((g["actions"]["top"], g["actions"]["gap"]), ("8px", "12px"), name)
            # #13125: the reply's time sits at the reply text's left edge, not after the hidden buttons.
            rt = g["reply_time"]
            self.assertLessEqual(abs(rt["time"]["left"] - rt["answer"]["left"]), 1, f"{name}: the reply time is indented")

    def test_composer_is_a_lifted_pill_the_width_of_the_text_column(self) -> None:
        for name, g in self.reading().items():
            c = g["compose"]
            self.assertEqual(c["radius"], "28px", name)
            self.assertTrue(44 <= c["box"]["h"] <= 52, f"{name}: one-line pill is {c['box']['h']} px tall")
            self.assertGreaterEqual(g["inner_h"] - c["box"]["bottom"], 20, f"{name}: the pill sits on the bottom edge")
            self.assertEqual((c["border_top"], c["bg"]), ("0px", "rgba(0, 0, 0, 0)"), f"{name}: the composer is a raised strip")
            self.assertLessEqual(abs(c["box"]["w"] - g["thread"]["w"]), 1, f"{name}: the pill is not the column width")

    def test_side_padding_is_32_to_64_px_on_tablet_and_laptop(self) -> None:
        r = self.reading()
        for name in ("laptop", "tablet"):
            self.assertTrue(32 <= r[name]["side"] <= 64, f"{name}: side padding {r[name]['side']}")
        # #13125: a 390 px phone has 7vw, 27.3 px: wider than the old 16 px, still under the tablet's 32 px.
        self.assertTrue(24 <= r["phone"]["side"] < 32, f"phone: side padding {r['phone']['side']}")


if __name__ == "__main__":
    unittest.main(verbosity=2)
