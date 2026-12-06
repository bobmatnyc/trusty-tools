"""Assistant bar, tab switch and full-width chat (#12453, MB183c).

Why: the owner asked for the selected assistant as the topmost, full-width
bar in that assistant's colour, a switch with more weight than a dropdown,
the thread as the second header, and a chat that spans the window with slight
gutters.
What: ``LookTests`` runs the page script under Node (the stand-in DOM of
``test_threads_client.py``) and checks the default letter icon and palette
colour, the ``look`` contract with hostile input, the black-or-white ink rule
and the tab semantics. ``RuleTests`` checks the declared transition and its
reduced-motion rule. ``BarBrowserTests`` loads the page into ``srcdoc``
iframes 2560, 1728, 1440, 820 and 390 px wide in headless Chrome, with a
stand-in ``fetch`` that lists five assistants and opens a thread holding an
owner message, a long answer and a table, and measures bar 1, bar 2, the
tabs, a switch, the column, the 120ch line cap and the page width.
Limits: the Foundry fonts do not load in the frame (cross-origin), so the
character count of a line uses a fallback font; the ``ch`` cap is exact.
Skipped when node or Chrome is not installed.
Run: ``python3 -m unittest -v test_assistant_bar`` from this directory.
"""

from __future__ import annotations

import html
import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import urllib.request
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_assistants import MockCase  # noqa: E402
from test_layout import chrome  # noqa: E402
from test_threads_client import HARNESS as BASE_HARNESS  # noqa: E402

PAGE = Path(__file__).resolve().parent / "static" / "index.html"
# The five assistant ids of the existing fixtures (mock_stream.py, test_header_projects.py).
FIXTURE = [("mock-a", "Mock A"), ("mock-b", "Mock B"), ("uat", "uat helper"), ("other", "Other One"), ("empty", "Empty One")]
HOSTILE_ICON = '<img src=x onerror="alert(1)">'
HOSTILE_COLOR = "red;background:url(x)"
NAMED = ["#000000", "#ffffff", "#808080", "#ffff00", "#0000ff"]


def palette() -> list[str]:
    return json.loads(re.search(r"const PALETTE = (\[[^\]]*\]);", PAGE.read_text(encoding="utf-8")).group(1))


def slot(aid: str) -> int:
    """The page's slot function, restated: (h * 31 + c) mod 2^32, high half folded in, mod 8."""
    h = 0
    for ch in aid:
        h = (h * 31 + ord(ch)) & 0xFFFFFFFF
    return (h ^ (h >> 16)) % 8


def luminance(hex_: str) -> float:
    c = [int(hex_[i:i + 2], 16) / 255 for i in (1, 3, 5)]
    r, g, b = (v / 12.92 if v <= 0.04045 else ((v + 0.055) / 1.055) ** 2.4 for v in c)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def ratio(a: str, b: str) -> float:
    la, lb = luminance(a), luminance(b)
    return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)


def css_vars(css: str) -> dict[str, str]:
    return dict(re.findall(r"(--[\w-]+):\s*([^;]+)", css or ""))


NODE = BASE_HARNESS[: BASE_HARNESS.index("const calls = [];")] + r"""
const ASSISTANTS = JSON.parse(process.argv[3]);
global.fetch = async (url) => {
  let body = { mode: "console", backend: "fixture", default: ASSISTANTS[0].id, assistants: ASSISTANTS };
  if (url.startsWith("/api/threads")) body = { threads: [], assistants: [] };
  else if (url !== "/api/assistants") body = { roots: [], turns: [] };
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 30));
const strip = document.getElementById("assistant");
const tabOf = (aid) => strip.children.find((t) => t.dataset.aid === aid);
const part = (t, cls) => t.children.find((c) => c.className === cls);
const all = [];
const walk = (n) => { all.push(n); (n.children || []).forEach(walk); };
const snap = () => ({
  chrome: byId.chrome.style.cssText, bar_icon: byId["ab-icon"].textContent, bar_name: byId["ab-name"].textContent,
  labelled_by: byId.events.attrs["aria-labelledby"],
  tabs: strip.children.map((t) => ({ aid: t.dataset.aid, tag: t.tagName, id: t.id, role: t.attrs.role, selected: t.attrs["aria-selected"],
    controls: t.attrs["aria-controls"], tabindex: t.tabIndex, icon: part(t, "ab-icon").textContent,
    icon_hidden: part(t, "ab-icon").attrs["aria-hidden"], label: part(t, "ab-label").textContent, css: t.style.cssText })) });
(async () => {
  new Function(code)();
  await tick(); await tick();
  const out = { load: snap() };
  strip.onclick({ target: { closest: () => tabOf(ASSISTANTS[1].id) } }); await tick();
  out.switched = snap();
  walk(strip); walk(document.getElementById("assistant-bar"));
  out.texts = all.map((n) => [n.tagName, n.textContent, JSON.stringify(n.attrs || {}), JSON.stringify(n.style || {})]);
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


def run_node(assistants: list[dict[str, Any]]) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(NODE, encoding="utf-8")
        run = subprocess.run(["node", str(script), str(PAGE), json.dumps(assistants)],
                             capture_output=True, text=True, timeout=60, check=False)
    if run.returncode != 0:
        raise AssertionError(run.stderr)
    return json.loads(run.stdout.strip().splitlines()[-1])


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class LookTests(unittest.TestCase):
    def fixture(self, **looks: dict[str, str]) -> list[dict[str, Any]]:
        out = [{"id": a, "name": n, "instructions": "", "answering": 0} for a, n in FIXTURE]
        for aid, look in looks.items():
            out.append({"id": aid, "name": aid.title(), "instructions": "", "answering": 0, "look": look})
        return out

    def test_defaults_are_a_letter_and_a_palette_colour_fixed_by_the_id(self) -> None:
        first, again = run_node(self.fixture()), run_node(self.fixture())
        pal = palette()
        self.assertEqual(len(pal), 8)
        self.assertTrue(all(re.fullmatch(r"#[0-9a-f]{6}", c) for c in pal), pal)
        tabs = first["load"]["tabs"]
        self.assertEqual([t["icon"] for t in tabs], ["M", "M", "U", "O", "E"])
        colors = [css_vars(t["css"])["--tab-color"] for t in tabs]
        self.assertEqual(colors, [pal[slot(a)] for a, _ in FIXTURE])
        self.assertEqual(len(set(colors)), 5, f"two fixture ids share a colour: {colors}")
        self.assertEqual(again["load"]["tabs"], tabs, "the same id must get the same look on every load")

    def test_a_valid_look_is_used_and_a_hostile_one_falls_back(self) -> None:
        got = run_node(self.fixture(fox={"icon": "\U0001F98A", "color": "#00AA88"}, two={"icon": "Zq", "color": "#ffff00"},
                                    bad={"icon": HOSTILE_ICON, "color": HOSTILE_COLOR}, long={"icon": "abc", "color": "#12345"}))
        tabs = {t["aid"]: t for t in got["load"]["tabs"]}
        self.assertEqual((tabs["fox"]["icon"], css_vars(tabs["fox"]["css"])["--tab-color"]), ("\U0001F98A", "#00aa88"))
        self.assertEqual((tabs["two"]["icon"], css_vars(tabs["two"]["css"])["--tab-color"]), ("Zq", "#ffff00"))
        pal = palette()
        self.assertEqual((tabs["bad"]["icon"], css_vars(tabs["bad"]["css"])["--tab-color"]), ("B", pal[slot("bad")]))
        self.assertEqual((tabs["long"]["icon"], css_vars(tabs["long"]["css"])["--tab-color"]), ("L", pal[slot("long")]))
        dump = json.dumps(got["texts"])
        for hostile in ("<img", "onerror", "url(x)", "background:"):
            self.assertNotIn(hostile, dump, "hostile look input reached the DOM")
        src = PAGE.read_text(encoding="utf-8")
        self.assertIsNone(re.search(r"\.(innerHTML|outerHTML)\s*=|insertAdjacentHTML", src), "the page writes markup")

    def test_ink_is_black_or_white_by_the_higher_contrast_and_at_least_4_5(self) -> None:
        looks = {f"c{i}": {"icon": "C", "color": c} for i, c in enumerate(palette() + NAMED)}
        tabs = {t["aid"]: css_vars(t["css"]) for t in run_node(self.fixture(**looks))["load"]["tabs"]}
        for aid, look in looks.items():
            color, ink = tabs[aid]["--tab-color"], tabs[aid]["--tab-ink"]
            self.assertEqual(color, look["color"])
            self.assertIn(ink, ("#000000", "#ffffff"), aid)
            other = "#ffffff" if ink == "#000000" else "#000000"
            self.assertGreaterEqual(ratio(color, ink), ratio(color, other), f"{color}: the lower-contrast ink")
            self.assertGreaterEqual(ratio(color, ink), 4.5, f"{color} on {ink}")

    def test_tabs_carry_tab_semantics_and_a_switch_moves_bar_one(self) -> None:
        got = run_node(self.fixture())
        load, sw = got["load"], got["switched"]
        for t in load["tabs"]:
            self.assertEqual((t["tag"], t["role"], t["controls"], t["icon_hidden"]), ("button", "tab", "events", "true"))
        self.assertEqual([(t["selected"], t["tabindex"]) for t in load["tabs"]], [("true", 0)] + [("false", -1)] * 4)
        self.assertEqual([t["label"] for t in load["tabs"]], [n for _, n in FIXTURE])
        self.assertEqual((load["bar_icon"], load["bar_name"], load["labelled_by"]), ("M", "Mock A", "ab-tab-mock-a"))
        self.assertEqual([t["selected"] for t in sw["tabs"]], ["false", "true", "false", "false", "false"])
        self.assertEqual((sw["bar_icon"], sw["bar_name"], sw["labelled_by"]), ("M", "Mock B", "ab-tab-mock-b"))
        self.assertEqual(css_vars(sw["chrome"])["--ta-color"], palette()[slot("mock-b")])
        self.assertNotEqual(load["chrome"], sw["chrome"], "a switch must recolour bar 1")


class RuleTests(unittest.TestCase):
    def test_a_switch_recolours_in_about_200ms_and_reduced_motion_stops_it(self) -> None:
        style = PAGE.read_text(encoding="utf-8").split("<style>", 1)[1].split("</style>", 1)[0]
        for sel in (r"#assistant-bar \{", r"\nheader \{", r"\.ab-tab \{"):
            rule = re.search(sel + r"([^}]*)\}", style).group(1)
            self.assertRegex(rule, r"transition:[^;]*\.2s", sel)
        reduced = re.search(r"@media \(prefers-reduced-motion: reduce\) \{([^}]*)\{ transition: none; \}", style).group(1)
        for sel in ("#assistant-bar", "header", ".ab-tab"):
            self.assertIn(sel, reduced)


# A stand-in fetch for the frame: five assistants and, for each, one saved thread.
STUB = r"""
(function () {
  const A = __ASSISTANTS__, PICK = __PICK__, THEME = __THEME__;
  const para = "The plan for this week keeps the review on Tuesday and moves the release check to Thursday, after the fixture data is refreshed. ";
  const reply = [para.repeat(6), "Second, the owner asked for the table below; it lists the open items by week.", para.repeat(2)].join("\n\n");
  const thread = (aid) => ({ id: "thr_" + "1".repeat(16), assistant: aid, name: "Week plan for " + aid, name_source: "model",
    project: "notes", project_source: "root", parent: null, created: 1, updated: 2, turn_count: 1 });
  const turn = { turn_id: "t1", at: "09:00", text: "What is on this week, and can you put the open items in a table?", attachments: [],
    reply, result: reply, state: "done", worked_ms: 1200, work: [],
    viz: { kind: "table", columns: ["Week", "Open", "Done", "Owner"], rows: [["49", "4", "9", "team"], ["50", "6", "3", "team"], ["51", "2", "1", "team"]], source: "values in this answer" } };
  const json = (body, status) => new Response(JSON.stringify(body), { status: status || 200, headers: { "content-type": "application/json" } });
  window.fetch = async (url) => {
    url = String(url);
    let m;
    if (url === "/api/assistants") return json({ mode: "mock", backend: "fixture", default: A[2].id, assistants: A });
    if ((m = /^\/api\/threads\?assistant=([\w-]+)$/.exec(url))) return json({ threads: [thread(m[1])], assistants: [m[1]], projects: [] });
    if ((m = /^\/api\/assistants\/([\w-]+)\/threads\/thr_/.exec(url))) return json({ ...thread(m[1]), turns: [turn] });
    if (url === "/api/docs/roots") return json({ roots: [] });
    return json({ error: "not in the stand-in" }, 404);
  };
  window.EventSource = function () { return { addEventListener() {}, close() {} }; };
  addEventListener("load", () => setTimeout(() => {
    if (THEME) document.documentElement.dataset.theme = THEME;
    if (PICK) document.querySelector('[role="tab"][data-aid="' + PICK + '"]').click();
  }, 400));
})();
"""


def stubbed_page(base: str, page: str, pick: str = "", theme: str = "") -> str:
    """The served page with a base URL and the stand-in fetch ahead of its own scripts."""
    assistants = [{"id": a, "name": n, "instructions": "", "answering": 0} for a, n in FIXTURE]
    stub = (STUB.replace("__ASSISTANTS__", json.dumps(assistants)).replace("__PICK__", json.dumps(pick))
            .replace("__THEME__", json.dumps(theme)))
    return page.replace("<head>", f'<head><base href="{base}/"><script>{stub}</script>', 1)


WIDTHS = {"w2560": 2560, "w1728": 1728, "w1440": 1440, "w820": 820, "w390": 390}
PROBE = r"""
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const box = (el) => { const r = el.getBoundingClientRect(); return { w: r.width, h: r.height, top: r.top, bottom: r.bottom, left: r.left, right: r.right }; };
function firstLineChars(p) {
  const t = p.firstChild, d = p.ownerDocument, r = d.createRange();
  let n = 0, top = null;
  for (let i = 0; i < t.length; i++) {
    r.setStart(t, i); r.setEnd(t, i + 1);
    const rect = r.getClientRects()[0]; if (!rect) continue;
    if (top === null) top = rect.top; else if (rect.top > top + 2) break;
    n = i + 1;
  }
  return n;
}
function measure(id) {
  const d = document.getElementById(id).contentDocument, w = d.defaultView, cs = (el) => w.getComputedStyle(el), $ = (x) => d.getElementById(x);
  const bar = $("assistant-bar"), hdr = d.querySelector("header"), th = d.querySelector(".thread:not([hidden])");
  const tabs = [...d.querySelectorAll('#assistant [role="tab"]')];
  const p = th.querySelector(".ev.assistant .bubble > p"), ob = th.querySelector(".ev.owner .bubble"), viz = th.querySelector(".viz");
  const ch = d.createElement("span"); ch.style.cssText = "position:absolute;visibility:hidden;width:120ch"; p.append(ch);
  const ch120 = ch.getBoundingClientRect().width; ch.remove();
  const och = d.createElement("span"); och.style.cssText = "position:absolute;visibility:hidden;width:120ch"; ob.append(och);
  const och120 = och.getBoundingClientRect().width; och.remove();
  return { inner: w.innerWidth, page_scroll_w: d.documentElement.scrollWidth,
    top_el: (d.elementFromPoint(4, 4) || {}).closest ? !!d.elementFromPoint(4, 4).closest("#assistant-bar") : false,
    bar: box(bar), bar_bg: cs(bar).backgroundColor, bar_ink: cs($("ab-name")).color, bar_icon: $("ab-icon").textContent,
    bar_name: $("ab-name").textContent, bar_transition: cs(bar).transitionDuration,
    header: box(hdr), header_line: [cs(hdr).borderTopWidth, cs(hdr).borderTopColor], header_has_switch: !!hdr.querySelector("#assistant"),
    title: $("thread-title").textContent, sub: $("thread-sub").textContent, project: box($("hdr-project")), new_btn: box($("new-btn")), more_btn: box($("more-btn")),
    tabs: tabs.map((t) => ({ aid: t.dataset.aid, selected: t.getAttribute("aria-selected"), icon: t.querySelector(".ab-icon").textContent,
      label: t.querySelector(".ab-label").textContent, label_w: t.querySelector(".ab-label").getBoundingClientRect().width,
      shadow: cs(t).boxShadow, bg: cs(t).backgroundColor })),
    strip: box($("assistant")), side: parseFloat(cs($("events")).paddingLeft), thread: box(th),
    para: { box: box(p), max: cs(p).maxWidth, ch120, chars: firstLineChars(p), size: cs(p).fontSize, align: cs(p).textAlign },
    owner: { box: box(ob), ch120: och120 }, viz: viz ? box(viz) : null, compose: box($("compose-box")),
    drawer_inner: box(d.querySelector("#drawer .inner")), drawer_pad: parseFloat(cs(d.querySelector("#drawer .inner")).paddingLeft),
    update_hidden: $("update-bar").hidden, bubble_bg: [cs(p).backgroundColor, cs(p.parentElement).backgroundColor] };
}
async function keyboard(id) {
  const d = document.getElementById(id).contentDocument, w = d.defaultView;
  const tabs = () => [...d.querySelectorAll('#assistant [role="tab"]')], sel = () => tabs().find((t) => t.getAttribute("aria-selected") === "true");
  const start = sel(); start.focus();
  const key = (k) => d.activeElement.dispatchEvent(new w.KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
  key("ArrowRight"); const right = d.activeElement.dataset.aid;
  key("End"); const end = d.activeElement.dataset.aid;
  key("ArrowRight"); const wrap = d.activeElement.dataset.aid;
  const still = sel().dataset.aid;
  d.activeElement.click(); await sleep(300);
  return { start: start.dataset.aid, right, end, wrap, still, after: sel().dataset.aid, focus: d.activeElement.dataset.aid,
    tabindex: tabs().map((t) => t.tabIndex), bar_bg: w.getComputedStyle(d.getElementById("assistant-bar")).backgroundColor,
    line: w.getComputedStyle(d.querySelector("header")).borderTopColor };
}
addEventListener("load", async () => {
  await sleep(1500);
  const out = {};
  for (const id of WIDTH_IDS) { try { out[id] = measure(id); } catch (e) { out[id] = { error: String(e) }; } }
  try { out.keys = await keyboard("w1440"); } catch (e) { out.keys = { error: String(e) }; }
  document.getElementById("out").textContent = JSON.stringify(out);
});
"""


def rgb(hex_: str) -> str:
    return "rgb({}, {}, {})".format(*(int(hex_[i:i + 2], 16) for i in (1, 3, 5)))


@unittest.skipUnless(chrome(), "Chrome is not installed")
class BarBrowserTests(MockCase):
    got: dict

    def setUp(self) -> None:
        super().setUp()
        with urllib.request.urlopen(self.base + "/", timeout=5) as r:
            page = stubbed_page(self.base, r.read().decode("utf-8"))
        frames = "".join(f'<iframe id="{k}" style="width:{w}px;height:900px;border:0;display:block" srcdoc="{html.escape(page, quote=True)}"></iframe>'
                         for k, w in WIDTHS.items())
        with tempfile.TemporaryDirectory() as d:
            probe = Path(d) / "probe.html"
            probe.write_text(f"<!doctype html><html><body>{frames}<pre id=out></pre><script>const WIDTH_IDS = {json.dumps(list(WIDTHS))};{PROBE}</script></body></html>")
            run = subprocess.run(
                [chrome(), "--headless=new", "--disable-gpu", "--no-first-run", "--no-default-browser-check", "--hide-scrollbars",
                 "--use-mock-keychain", "--force-prefers-reduced-motion", "--password-store=basic", "--disable-extensions",
                 f"--user-data-dir={d}/profile", "--window-size=2700,1000", "--virtual-time-budget=8000", "--dump-dom", probe.as_uri()],
                capture_output=True, text=True, timeout=90, check=False)
        m = re.search(r'<pre id="out">([^<]*)</pre>', run.stdout)
        self.assertTrue(m and m.group(1), f"no probe output; stderr: {run.stderr[-500:]}")
        self.got = json.loads(html.unescape(m.group(1)))
        for k in WIDTHS:
            self.assertNotIn("error", self.got[k], f"{k}: {self.got[k].get('error')}")
        print("\nmeasured:", json.dumps({k: {x: self.got[k][x] for x in ("inner", "side", "thread", "para", "owner")} for k in WIDTHS}), file=sys.stderr)

    def test_bar_one_is_first_full_width_44px_in_the_assistant_colour(self) -> None:
        uat = palette()[slot("uat")]
        for k, g in self.got.items():
            if k not in WIDTHS:
                continue
            self.assertTrue(g["top_el"], f"{k}: bar 1 is not the first element")
            self.assertEqual((g["bar"]["top"], g["bar"]["left"], g["bar"]["w"]), (0, 0, g["inner"]), k)
            self.assertTrue(40 <= g["bar"]["h"] <= 48, f"{k}: bar 1 is {g['bar']['h']} px high")
            self.assertEqual(g["bar_bg"], rgb(uat), k)
            self.assertEqual(g["bar_ink"], "rgb(255, 255, 255)", k)
            self.assertEqual((g["bar_icon"], g["bar_name"]), ("U", "uat helper"), k)
            self.assertEqual(g["bar_transition"], "0s", f"{k}: reduced motion keeps a transition")

    def test_bar_two_is_the_thread_header_with_a_3px_line_and_no_switch(self) -> None:
        uat = palette()[slot("uat")]
        for k in WIDTHS:
            g = self.got[k]
            self.assertLessEqual(abs(g["header"]["top"] - g["bar"]["bottom"]), 0.5, f"{k}: bar 2 is not under bar 1")
            self.assertEqual(g["header_line"], ["3px", rgb(uat)], k)
            self.assertFalse(g["header_has_switch"], k)
            self.assertEqual(g["title"], "Week plan for uat", k)
            self.assertIn("notes", g["sub"], k)
            for part in ("project", "new_btn", "more_btn"):
                self.assertGreater(g[part]["w"], 0, f"{k}: {part} not shown")
            self.assertTrue(g["update_hidden"], k)
            self.assertEqual(g["bubble_bg"], ["rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)"], f"{k}: body text on a colour")

    def test_one_tab_per_assistant_icon_only_at_820_and_no_page_scroll_at_390(self) -> None:
        for k in WIDTHS:
            g = self.got[k]
            self.assertEqual([t["aid"] for t in g["tabs"]], [a for a, _ in FIXTURE], k)
            self.assertEqual([t["selected"] for t in g["tabs"]], ["false", "false", "true", "false", "false"], k)
            self.assertEqual([t["label"] for t in g["tabs"]], [n for _, n in FIXTURE], f"{k}: a tab lost its accessible name")
            self.assertTrue(all(t["icon"] for t in g["tabs"]), k)
            narrow = g["inner"] <= 820
            self.assertTrue(all((t["label_w"] <= 1) == narrow for t in g["tabs"]), f"{k}: tab names {'shown' if narrow else 'hidden'}")
            self.assertLessEqual(g["page_scroll_w"], g["inner"], f"{k}: the page scrolls sideways")
            self.assertLessEqual(g["strip"]["right"], g["inner"], f"{k}: the strip leaves the window")
            sel = next(t for t in g["tabs"] if t["selected"] == "true")
            self.assertIn(rgb(palette()[slot("uat")]), sel["shadow"], f"{k}: no selected-tab mark in the assistant colour")

    def test_keyboard_moves_focus_along_the_tabs_and_activation_switches(self) -> None:
        k = self.got["keys"]
        self.assertNotIn("error", k)
        self.assertEqual((k["start"], k["right"], k["end"], k["wrap"], k["still"]), ("uat", "other", "empty", "mock-a", "uat"))
        self.assertEqual((k["after"], k["focus"]), ("mock-a", "mock-a"), "activation must switch and keep focus on the tab")
        self.assertEqual(k["tabindex"], [0, -1, -1, -1, -1])
        color = rgb(palette()[slot("mock-a")])
        self.assertEqual((k["bar_bg"], k["line"]), (color, color), "a switch must recolour bar 1 and the line")

    def test_the_column_spans_the_window_less_32px_gutters_and_16px_on_phones(self) -> None:
        for k in WIDTHS:
            g = self.got[k]
            side = 16 if g["inner"] <= 640 else 32
            self.assertEqual(g["side"], side, k)
            self.assertAlmostEqual(g["thread"]["left"], side, delta=0.5, msg=k)
            self.assertAlmostEqual(g["thread"]["w"], g["inner"] - 2 * side, delta=0.5, msg=k)
            for part in ("viz", "compose"):
                self.assertAlmostEqual(g[part]["w"], g["thread"]["w"], delta=1, msg=f"{k}: {part} is not the column width")
            self.assertAlmostEqual(g["drawer_inner"]["w"] - 2 * g["drawer_pad"], g["thread"]["w"], delta=1, msg=f"{k}: drawer")

    def test_answer_lines_and_the_owner_pill_are_capped_at_120ch(self) -> None:
        for k in WIDTHS:
            g = self.got[k]
            p, o, t = g["para"], g["owner"], g["thread"]
            self.assertEqual((p["size"], p["align"]), ("17px", "left"), k)
            self.assertAlmostEqual(p["box"]["w"], min(p["ch120"], t["w"]), delta=1, msg=f"{k}: paragraph width")
            self.assertAlmostEqual(p["box"]["left"], t["left"], delta=0.5, msg=k)
            share = 0.92 if g["inner"] <= 640 else 0.85  # the phone rule is unchanged
            self.assertLessEqual(o["box"]["w"], min(share * t["w"], o["ch120"] + 44) + 1, f"{k}: owner pill too wide")
            self.assertAlmostEqual(o["box"]["right"], t["right"], delta=1, msg=f"{k}: owner pill not right-aligned")


if __name__ == "__main__":
    unittest.main(verbosity=2)
