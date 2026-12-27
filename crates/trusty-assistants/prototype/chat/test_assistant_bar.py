"""Assistant bar, menu switch and full-width chat (#12453, MB183c).

Why: the owner asked for the selected assistant as the topmost, full-width
bar in that assistant's colour, a centered dropdown like the iPhone app,
the thread as the second header, and a chat that spans the window with slight
gutters.
What: ``LookTests`` runs the page script under Node (the stand-in DOM of
``test_threads_client.py``) and checks the default letter icon and palette
colour, the ``look`` contract with hostile input, the black-or-white ink rule,
the menu semantics and the neutral bar 1 of an unlisted assistant.
``RuleTests`` checks the declared transition and its reduced-motion rule.
``ContrastTests`` composites each bar and menu item state's background from the
page's CSS and checks every glyph at 4.5:1. ``BarBrowserTests`` loads the
page into ``srcdoc`` iframes 2560, 1728, 1440, 820, 768, 390 and 320 px wide in
headless Chrome, with a stand-in ``fetch`` that lists five assistants and
opens a thread holding a long owner message, a long answer with a code block
and a table, and measures bar 1, bar 2, the menu, a switch, the column,
characters per line (streaming, failed, closed and rendered) and the page
width.
Limits: the served fonts do not load in the frame (cross-origin), so IBM
Plex Sans is inlined as a data URL; the other Foundry faces fall back.
Skipped when node or Chrome is not installed.
Run: ``python3 -m unittest -v test_assistant_bar`` from this directory.
"""

from __future__ import annotations

import base64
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
from test_stream_reader import STREAM_STUB  # noqa: E402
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
  expanded: byId["ab-current"].attrs["aria-expanded"],
  tabs: strip.children.map((t) => ({ aid: t.dataset.aid, tag: t.tagName, id: t.id, role: t.attrs.role, selected: t.attrs["aria-checked"],
    tabindex: t.tabIndex, icon: part(t, "ab-icon").textContent,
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


# #12453: "late" is an assistant missing from /api/assistants. The server's list may still name one of its
# threads; the page never shows it. Mode "race": a reload drew late's saved thread, the owner pressed New chat,
# and the assistant list, now without late, arrives before the answer to that press.
STALE_NODE = BASE_HARNESS[: BASE_HARNESS.index("const calls = [];")] + r"""
const ASSISTANTS = JSON.parse(process.argv[3]);
const LATE = { id: "thr_" + "7".repeat(16), assistant: "late", name: "late plan", name_source: "model", project: "notes",
  project_source: "root", parent: null, created: 1, updated: 2, turn_count: 0 };
const race = process.argv[4] === "race";
let answerNew = null;
if (race) global.sessionStorage = { setItem() {}, getItem: (k) => (k !== "trusty.chat.session.v1" ? null : JSON.stringify([
  ["selected", { aid: "late", tid: LATE.id }], ["assistants", [{ id: "late", name: "Late One" }]],
  ["/api/assistants/late/threads/" + LATE.id, { ...LATE, turns: [] }]])) };
global.fetch = async (url, opts) => {
  let body = { roots: [], turns: [] };
  if (opts && opts.method === "POST" && url === "/api/assistants/late/threads") {
    await new Promise((r) => { answerNew = r; });
    return { ok: true, status: 200, json: async () => ({ ...LATE, name: "New thread", name_source: "new" }) };
  }
  if (url === "/api/assistants") body = { mode: "console", backend: "fixture", default: ASSISTANTS[0].id, assistants: ASSISTANTS };
  else if (url.startsWith("/api/threads?assistant=")) body = { threads: [LATE], assistants: ["late"], projects: [] };
  else if (url.startsWith("/api/threads")) body = { threads: [], assistants: [] };
  else if (url === "/api/assistants/late/threads/" + LATE.id) body = { ...LATE, turns: [] };
  return { ok: true, status: 200, json: async () => body };
};
const tick = () => new Promise((r) => setTimeout(r, 30));
const strip = document.getElementById("assistant");
const snap = () => ({ chrome: byId.chrome.style.cssText, bar_icon: byId["ab-icon"].textContent, bar_name: byId["ab-name"].textContent,
  expanded: byId["ab-current"].attrs["aria-expanded"], selected: strip.children.map((t) => t.attrs["aria-checked"]),
  tabindex: strip.children.map((t) => t.tabIndex), tab_ids: strip.children.map((t) => t.id) });
// The stand-in DOM's remove() does nothing; the menu's items need the real one here.
strip.append = (x) => { strip.children.push(x); x.remove = () => strip.children.splice(strip.children.indexOf(x), 1); };
(async () => {
  new Function(code)();
  if (race) {
    const out = { restored: snap() };
    byId["new-btn"].onclick(); await tick(); await tick();
    out.load = snap();
    answerNew(); await tick();
    out.opened = snap();
    console.log(JSON.stringify(out)); return;
  }
  await tick(); await tick();
  const out = { load: snap() };
  byId["menu-btn"].onclick(); await tick();
  byId["tab-threads"].onclick(); await tick();
  let row = null;
  const find = (n) => { if (n.dataset && n.dataset.threadId === LATE.id) row = n; (n.children || []).forEach(find); };
  find(byId["threads-list"]);
  out.foreignVisible = !!row;
  out.opened = snap();
  console.log(JSON.stringify(out));
})().catch((e) => { console.error(e); process.exit(1); });
"""


def run_node(assistants: list[dict[str, Any]], harness: str = NODE, mode: str = "") -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as d:
        script = Path(d) / "harness.js"
        script.write_text(harness, encoding="utf-8")
        run = subprocess.run(["node", str(script), str(PAGE), json.dumps(assistants), mode],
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
        got = run_node(self.fixture(fox={"icon": "\N{FOX FACE}", "color": "#00AA88"}, two={"icon": "Zq", "color": "#ffff00"},
                                    bad={"icon": HOSTILE_ICON, "color": HOSTILE_COLOR}, long={"icon": "abc", "color": "#12345"}))
        tabs = {t["aid"]: t for t in got["load"]["tabs"]}
        self.assertEqual((tabs["fox"]["icon"], css_vars(tabs["fox"]["css"])["--tab-color"]), ("\N{FOX FACE}", "#00aa88"))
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

    def test_choices_carry_menu_semantics_and_a_switch_moves_bar_one(self) -> None:
        got = run_node(self.fixture())
        load, sw = got["load"], got["switched"]
        for t in load["tabs"]:
            self.assertEqual((t["tag"], t["role"], t["icon_hidden"]), ("button", "menuitemradio", "true"))
        self.assertEqual([(t["selected"], t["tabindex"]) for t in load["tabs"]], [("true", -1)] + [("false", -1)] * 4)
        self.assertEqual([t["label"] for t in load["tabs"]], [n for _, n in FIXTURE])
        self.assertEqual((load["bar_icon"], load["bar_name"]), ("M", "Mock A"))
        self.assertEqual([t["selected"] for t in sw["tabs"]], ["false", "true", "false", "false", "false"])
        self.assertEqual((sw["bar_icon"], sw["bar_name"]), ("M", "Mock B"))
        self.assertEqual(sw["expanded"], "false")
        self.assertEqual(css_vars(sw["chrome"])["--ta-color"], palette()[slot("mock-b")])
        self.assertNotEqual(load["chrome"], sw["chrome"], "a switch must recolour bar 1")

    def test_an_unlisted_assistant_cannot_replace_the_current_assistant(self) -> None:
        # #12453: bar 1 never shows an assistant other than the current one.
        got = run_node(self.fixture(), STALE_NODE)
        load, opened = got["load"], got["opened"]
        self.assertEqual(load["bar_name"], "Mock A")
        self.assertFalse(got["foreignVisible"])
        self.assertEqual(opened, load)
        self.assertIn('id="events" role="region" aria-labelledby="ab-name"', PAGE.read_text())
        self.assertIn('aria-controls="assistant" aria-expanded="false"', PAGE.read_text())
        self.assertEqual(opened["tabindex"], [-1] * len(FIXTURE), "menu items must not be in the tab order")

    def test_an_assistant_missing_from_the_list_gets_a_neutral_bar_one(self) -> None:
        # #12453: New chat pressed on a restored assistant that the server no longer lists.
        got = run_node(self.fixture(), STALE_NODE, "race")
        self.assertEqual((got["restored"]["bar_name"], got["load"]["bar_name"]), ("Late One", "Mock A"))
        opened = got["opened"]
        self.assertEqual((opened["bar_name"], opened["bar_icon"]), ("late", "?"), "bar 1 kept the previous assistant")
        self.assertNotIn("--ta-color", opened["chrome"], "bar 1 kept an assistant colour")
        self.assertEqual(opened["selected"], ["false"] * len(FIXTURE), "a menu item is marked selected")
        self.assertEqual(opened["tabindex"], [-1] * len(FIXTURE), "menu items must not be in the tab order")


class RuleTests(unittest.TestCase):
    def test_a_switch_recolours_in_about_200ms_and_reduced_motion_stops_it(self) -> None:
        style = PAGE.read_text(encoding="utf-8").split("<style>", 1)[1].split("</style>", 1)[0]
        for sel in (r"#assistant-bar \{", r"\nheader \{", r"\.ab-item \{"):
            rule = re.search(sel + r"([^}]*)\}", style).group(1)
            self.assertRegex(rule, r"transition:[^;]*\.2s", sel)
        reduced = re.search(r"@media \(prefers-reduced-motion: reduce\) \{([^}]*)\{ transition: none; \}", style).group(1)
        for sel in ("#assistant-bar", "header", ".ab-item"):
            self.assertIn(sel, reduced)


TOKENS = Path(__file__).resolve().parents[4] / "docs" / "design" / "UI" / "design-system" / "tokens.css"
CONTRAST_COLOURS = ["#808080", "#73785f", "#ffff00", "#0000ff"]


def ink_on(hex_: str) -> str:
    """The page's ink rule: white unless black has the higher contrast."""
    return "#ffffff" if ratio(hex_, "#ffffff") >= ratio(hex_, "#000000") else "#000000"


def over(top: str, share: float, under: str) -> str:
    """``top`` at ``share`` opacity composited over the opaque ``under`` (sRGB)."""
    return "#" + "".join(f"{round(int(top[i:i + 2], 16) * share + int(under[i:i + 2], 16) * (1 - share)):02x}" for i in (1, 3, 5))


class ContrastTests(unittest.TestCase):
    """#12453: every glyph in bar 1 and in a tab, against the background actually painted behind it."""

    style = PAGE.read_text(encoding="utf-8").split("<style>", 1)[1].split("</style>", 1)[0]

    def rule(self, sel: str) -> str:
        m = re.search(r"(?:^|\n)" + re.escape(sel) + r" \{([^}]*)\}", self.style)
        self.assertIsNotNone(m, sel)
        return m.group(1)

    def decl(self, sel: str, prop: str) -> str | None:
        m = re.search(r"(?:^|;)\s*" + prop + r":\s*([^;]+)", self.rule(sel))
        return m.group(1).strip() if m else None

    def paint(self, value: str | None, under: str, env: dict[str, str]) -> str:
        """The colour a background declaration leaves on screen over ``under``."""
        if value is None or value in ("none", "transparent"):
            return under
        if m := re.fullmatch(r"var\((--[\w-]+)\)", value):
            return env[m.group(1)]
        m = re.fullmatch(r"color-mix\(in srgb, (currentColor|var\(--[\w-]+\)) (\d+)%, transparent\)", value)
        self.assertIsNotNone(m, f"unknown background {value!r}")
        top = env["currentColor"] if m.group(1) == "currentColor" else env[m.group(1)[4:-1]]
        return over(top, int(m.group(2)) / 100, under)

    def ink(self, sel: str, inherited: str, env: dict[str, str]) -> str:
        value = self.decl(sel, "color")
        return inherited if value in (None, "inherit") else self.paint(value, inherited, env)

    def theme(self, dark: bool) -> dict[str, str]:
        css = TOKENS.read_text(encoding="utf-8")
        block = css.split("[data-theme='dark']", 1)[1] if dark else css.split(":root {", 1)[1]
        return {k: v.strip() for k, v in css_vars(block.split("}", 1)[0]).items() if k in ("--trusty-card-bg", "--trusty-text-primary", "--trusty-content-bg")}

    def glyphs(self, colour: str, dark: bool) -> dict[str, float]:
        ink = ink_on(colour)
        env = {"--ta-color": colour, "--ta-ink": ink, "--tab-color": colour, "--tab-ink": ink, **self.theme(dark)}
        bar = self.paint(self.decl("#assistant-bar", "background"), "#000000", env)
        bar_ink = self.ink("#assistant-bar", "#000000", env)
        out = {"bar name": ratio(bar_ink, bar)}
        icon_ink = self.ink("#ab-current .ab-icon", bar_ink, {**env, "currentColor": bar_ink})
        out["bar icon"] = ratio(icon_ink, self.paint(self.decl("#ab-current .ab-icon", "background"), bar, {**env, "currentColor": bar_ink}))
        tab_ink = self.ink(".ab-item", self.ink("#assistant", bar_ink, env), env)
        rest = self.paint(self.decl(".ab-item", "background"), self.paint(self.decl("#assistant", "background"), bar, env), {**env, "currentColor": tab_ink})
        out["tab label, rest"] = ratio(tab_ink, rest)
        for state, sel in (("hover", ".ab-item:hover"), ("focus", ".ab-item:focus-visible")):
            ink_s = self.ink(sel, tab_ink, {**env, "currentColor": tab_ink})
            out[f"tab label, {state}"] = ratio(ink_s, self.paint(self.decl(sel, "background"), rest, {**env, "currentColor": ink_s}))
        sel_rule = '.ab-item[aria-checked="true"]'
        sel_ink = self.ink(sel_rule, tab_ink, env)
        sel_bg = self.paint(self.decl(sel_rule, "background"), rest, env)
        out["tab label, selected"] = ratio(sel_ink, sel_bg)
        # hover on the selected tab: the later of the two rules sets the background (same specificity)
        hover_later = self.style.index(".ab-item:hover {") > self.style.index(sel_rule + " {")
        hover_sel = self.paint(self.decl(".ab-item:hover", "background"), sel_bg, {**env, "currentColor": sel_ink}) if hover_later else sel_bg
        out["tab label, selected hover"] = ratio(sel_ink, hover_sel)
        tab_icon_bg = self.paint(self.decl(".ab-item .ab-icon", "background"), rest, env)
        out["tab icon"] = ratio(self.ink(".ab-item .ab-icon", tab_ink, env), tab_icon_bg)
        return out

    def test_every_bar_and_tab_glyph_has_4_5_to_1_on_its_painted_background(self) -> None:
        table = {}
        for colour in palette() + CONTRAST_COLOURS:
            for dark in (False, True):
                got = self.glyphs(colour, dark)
                low = min(got, key=got.get)
                table[f"{colour} {'dark' if dark else 'light'}"] = f"{got[low]:.2f} ({low})"
                for glyph, r in got.items():
                    self.assertGreaterEqual(r, 4.5, f"{colour} {'dark' if dark else 'light'}: {glyph} is {r:.2f}:1")
        print("\ncontrast minimum:", json.dumps(table), file=sys.stderr)


# A stand-in fetch for the frame: five assistants and, for each, one saved thread.
STUB = r"""
(function () {
""" + STREAM_STUB + r"""
  const A = __ASSISTANTS__, PICK = __PICK__, THEME = __THEME__;
  const para = "The plan for this week keeps the review on Tuesday and moves the release check to Thursday, after the fixture data is refreshed. ";
  // #12453: a code block whose one line is wider than the column; it must keep the full column.
  const code = "```text\n" + "release-check --fixture refreshed --week 50 ".repeat(8) + "\n```";
  // #13125: an unbroken URL longer than a phone is wide; it must wrap, never widen the page.
  const url = "See https://example.com/" + "releasecheckfixturerefreshed".repeat(8) + "week50 for the log."; // no hyphen: no break point
  const reply = [para.repeat(6), "Second, the owner asked for the table below; it lists the open items by week.", code, url, para.repeat(2)].join("\n\n");
  const thread = (aid) => ({ id: "thr_" + "1".repeat(16), assistant: aid, name: "Week plan for " + aid, name_source: "model",
    project: "notes", project_source: "root", parent: null, created: 1, updated: 2, turn_count: 1 });
  const ask = "What is on this week, and can you put the open items in a table? I would like to see what moved since last week, ".repeat(4);
  const turn = { turn_id: "t1", at: "09:00", text: ask, attachments: [],
    reply, result: reply, state: "done", worked_ms: 1200, work: [],
    viz: { kind: "table", columns: ["Week", "Open", "Done", "Owner"], rows: [["49", "4", "9", "team"], ["50", "6", "3", "team"], ["51", "2", "1", "team"]], source: "values in this answer" } };
  const posted = []; // #13125: each sent turn as the server saved it, since a lost stream re-reads its thread
  const json = (body, status) => new Response(JSON.stringify(body), { status: status || 200, headers: { "content-type": "application/json" } });
  window.fetch = async (url) => {
    url = String(url);
    let m;
    if (url === "/api/assistants") return json({ mode: "mock", backend: "fixture", default: A[2].id, assistants: A });
    if ((m = /^\/api\/threads\?assistant=([\w-]+)$/.exec(url))) return json({ threads: [thread(m[1])], assistants: [m[1]], projects: [] });
    if ((m = /^\/api\/assistants\/([\w-]+)\/threads\/thr_/.exec(url))) return json({ ...thread(m[1]), turns: [turn, ...posted] });
    if ((m = /^\/api\/assistants\/([\w-]+)\/chat\/turn$/.exec(url))) {
      const id = "s" + Date.now();
      posted.push({ turn_id: id, at: "09:01", text: "", attachments: [], state: "open" }); // still running on the server
      return json({ turn_id: id, attachments: [], thread: thread(m[1]) });
    }
    if (url === "/api/docs/roots") return json({ roots: [] });
    return json({ error: "not in the stand-in" }, 404);
  };
  // Each stream is kept so the probe can fire its events (chunk, failure, done, error).
  window.__streams = sources; window.__fire = fire;
  addEventListener("load", () => setTimeout(() => {
    if (THEME) document.documentElement.dataset.theme = THEME;
    if (PICK) document.querySelector('[role="menuitemradio"][data-aid="' + PICK + '"]').click();
  }, 400));
})();
"""


PLEX = Path(__file__).resolve().parents[4] / "crates" / "trusty-code-gui" / "ui" / "public" / "fonts" / "ibm-plex-sans-var.woff2"
PLEX_URL = "url('/design/fonts/ibm-plex-sans-var.woff2')"


def stubbed_page(base: str, page: str, pick: str = "", theme: str = "", plex: bool = True) -> str:
    """The served page with a base URL and the stand-in fetch ahead of its own scripts.

    #12453: a frame cannot load the served font (cross-origin), so ``plex`` inlines IBM Plex Sans as a
    data URL; the line cap is measured with the page's real text font.
    """
    assistants = [{"id": a, "name": n, "instructions": "", "answering": 0} for a, n in FIXTURE]
    stub = (STUB.replace("__ASSISTANTS__", json.dumps(assistants)).replace("__PICK__", json.dumps(pick))
            .replace("__THEME__", json.dumps(theme)))
    if plex:
        assert PLEX_URL in page, "the page no longer loads IBM Plex Sans from this URL"
        page = page.replace(PLEX_URL, "url(data:font/woff2;base64," + base64.b64encode(PLEX.read_bytes()).decode("ascii") + ")")
    return page.replace("<head>", f'<head><base href="{base}/"><script>{stub}</script>', 1)


# #13125: 768 (tablet) and 320 (smallest phone) check the gutter token and the page width at both ends.
WIDTHS = {"w2560": 2560, "w1728": 1728, "w1440": 1440, "w820": 820, "w768": 768, "w390": 390, "w320": 320}
PROBE = r"""
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const box = (el) => { const r = el.getBoundingClientRect(); return { w: r.width, h: r.height, top: r.top, bottom: r.bottom, left: r.left, right: r.right }; };
// #12453: characters on each rendered line of el's text (a newline ends a line; a failure line is skipped).
function lines(el) {
  const d = el.ownerDocument, r = d.createRange(), w = d.createTreeWalker(el, 4), out = [];
  let n = 0, top = null;
  for (let t = w.nextNode(); t; t = w.nextNode()) {
    if (t.parentElement.closest(".failure, .rblock")) continue;
    for (let i = 0; i < t.length; i++) {
      if (t.data[i] === "\n") { if (n) out.push(n); n = 0; top = null; continue; }
      r.setStart(t, i); r.setEnd(t, i + 1);
      const rect = r.getClientRects()[0]; if (!rect) continue;
      if (top !== null && rect.top > top + 2) { out.push(n); n = 0; }
      if (n === 0) top = rect.top;
      n++;
    }
  }
  if (n) out.push(n);
  return out;
}
const PROSE = "The plan for this week keeps the review on Tuesday and moves the release check to Thursday, after the fixture data is refreshed. ".repeat(6);
// #12453: one real turn through the page's own stream path; the probe fires the stream's events.
async function stream(id) {
  const d = document.getElementById(id).contentDocument, w = d.defaultView, $ = (x) => d.getElementById(x);
  const send = async (q) => { $("text").value = q; $("compose").requestSubmit(); await sleep(300); return w.__streams[w.__streams.length - 1]; };
  const last = () => [...d.querySelectorAll(".thread:not([hidden]) .ev.assistant .bubble")].pop();
  const state = () => { const b = last(), s = b.querySelector(":scope > .stream"); return { lines: lines(b), cls: b.parentElement.className,
    kids: [...b.children].map((c) => c.className), w: s ? s.getBoundingClientRect().width : null, bubble_w: b.getBoundingClientRect().width }; };
  const fire = w.__fire;
  let es = await send("stream check");
  await fire(es, "chunk", { text: PROSE }); await sleep(50);
  const streaming = state();
  await fire(es, "failure", { error: "backend down" }); await fire(es, "done", {}); await sleep(300);
  const failed = state();
  es = await send("again");
  await fire(es, "chunk", { text: PROSE }); await es.drop();
  // #13125: the server still runs the turn; the clock jumps past FOLLOW_MS (240 s) so the stream-error re-read stops.
  const realNow = w.Date.now; w.Date.now = () => realNow() + 241000;
  await sleep(300); w.Date.now = realNow;
  const closed = state(), note = d.querySelector(".thread:not([hidden]) .ev.fail");
  return { streaming, failed, closed, fail_note: !!note, fail_text: note ? note.textContent : "" };
}
function measure(id) {
  const d = document.getElementById(id).contentDocument, w = d.defaultView, cs = (el) => w.getComputedStyle(el), $ = (x) => d.getElementById(x);
  const bar = $("assistant-bar"), hdr = d.querySelector("header"), th = d.querySelector(".thread:not([hidden])");
  const tabs = [...d.querySelectorAll('#assistant [role="menuitemradio"]')];
  const p = th.querySelector(".ev.assistant .bubble > p"), ob = th.querySelector(".ev.owner .bubble"), viz = th.querySelector(".viz");
  const ps = [...th.querySelectorAll(".ev.assistant .bubble > p")], code = th.querySelector(".ev.assistant .bubble > .rblock");
  return { inner: w.innerWidth, page_scroll_w: d.documentElement.scrollWidth,
    font: { plex: d.fonts.check("17px 'IBM Plex Sans'"), faces: [...d.fonts].filter((f) => f.family.includes("Plex Sans")).map((f) => f.status),
      family: cs(p).fontFamily },
    top_el: (d.elementFromPoint(4, 4) || {}).closest ? !!d.elementFromPoint(4, 4).closest("#assistant-bar") : false,
    bar: box(bar), badge_bg: cs($("ab-icon")).backgroundColor, bar_bg: cs(bar).backgroundColor, bar_ink: cs($("ab-name")).color, bar_icon: $("ab-icon").textContent,
    bar_name: $("ab-name").textContent, bar_transition: cs(bar).transitionDuration,
    header: box(hdr), header_line: [cs(hdr).borderTopWidth, cs(hdr).borderTopColor], header_has_switch: !!hdr.querySelector("#assistant"),
    title: $("thread-title").textContent, sub: $("thread-sub").textContent, project: box($("hdr-project")), new_btn: box($("new-btn")), more_btn: box($("more-btn")),
    tabs: tabs.map((t) => ({ aid: t.dataset.aid, selected: t.getAttribute("aria-checked"), icon: t.querySelector(".ab-icon").textContent,
      label: t.querySelector(".ab-label").textContent, label_w: t.querySelector(".ab-label").getBoundingClientRect().width,
      shadow: cs(t).boxShadow, bg: cs(t).backgroundColor })),
    strip: box($("ab-current")), closed: $("assistant").hidden, side: parseFloat(cs($("events")).paddingLeft), thread: box(th),
    events_scroll: { sw: $("events").scrollWidth, cw: $("events").clientWidth },
    para: { box: box(p), max: cs(p).maxWidth, lines: lines(p), all: ps.flatMap(lines), size: cs(p).fontSize, align: cs(p).textAlign },
    owner: { box: box(ob), lines: lines(ob) }, code: code ? box(code) : null, viz: viz ? box(viz) : null, compose: box($("compose-box")),
    drawer_inner: box(d.querySelector("#drawer .inner")), drawer_pad: parseFloat(cs(d.querySelector("#drawer .inner")).paddingLeft),
    update_hidden: $("update-bar").hidden, bubble_bg: [cs(p).backgroundColor, cs(p.parentElement).backgroundColor] };
}
async function keyboard(id) {
  const d = document.getElementById(id).contentDocument, w = d.defaultView;
  const tabs = () => [...d.querySelectorAll('#assistant [role="menuitemradio"]')], sel = () => tabs().find((t) => t.getAttribute("aria-checked") === "true");
  const button = d.getElementById("ab-current"), start = sel();
  button.click();
  if (d.activeElement !== start) throw Error("Current assistant must receive focus");
  const key = (k) => d.activeElement.dispatchEvent(new w.KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
  key("ArrowDown"); const right = d.activeElement.dataset.aid;
  key("End"); const end = d.activeElement.dataset.aid;
  key("ArrowDown"); const wrap = d.activeElement.dataset.aid;
  const still = sel().dataset.aid;
  key("Escape");
  if (!d.getElementById("assistant").hidden || d.activeElement !== button) throw Error("Escape did not dismiss");
  button.click(); key("Home"); d.activeElement.click(); await sleep(300);
  return { start: start.dataset.aid, right, end, wrap, still, after: sel().dataset.aid, focus: d.activeElement.id, closed: d.getElementById("assistant").hidden,
    tabindex: tabs().map((t) => t.tabIndex), badge_bg: w.getComputedStyle(d.getElementById("ab-icon")).backgroundColor, bar_bg: w.getComputedStyle(d.getElementById("assistant-bar")).backgroundColor,
    line: w.getComputedStyle(d.querySelector("header")).borderTopColor };
}
addEventListener("load", async () => {
  await sleep(1500);
  const out = {};
  for (const id of WIDTH_IDS) { try { out[id] = measure(id); } catch (e) { out[id] = { error: String(e) }; } }
  try { out.keys = await keyboard("w1440"); } catch (e) { out.keys = { error: String(e) }; }
  for (const id of ["w1728", "w2560"]) { try { out["stream_" + id] = await stream(id); } catch (e) { out["stream_" + id] = { error: String(e) }; } }
  document.getElementById("out").textContent = JSON.stringify(out);
});
"""


def rgb(hex_: str) -> str:
    return "rgb({}, {}, {})".format(*(int(hex_[i:i + 2], 16) for i in (1, 3, 5)))


@unittest.skipUnless(chrome(), "Chrome is not installed")
class BarBrowserTests(MockCase):
    got: dict
    plex = True  # #12453: measure with the page's text font

    def setUp(self) -> None:
        super().setUp()
        with urllib.request.urlopen(self.base + "/", timeout=5) as r:
            page = stubbed_page(self.base, r.read().decode("utf-8"), plex=self.plex)
        frames = "".join(f'<iframe id="{k}" style="width:{w}px;height:900px;border:0;display:block" srcdoc="{html.escape(page, quote=True)}"></iframe>'
                         for k, w in WIDTHS.items())
        with tempfile.TemporaryDirectory() as d:
            probe = Path(d) / "probe.html"
            probe.write_text(f"<!doctype html><html><body>{frames}<pre id=out></pre><script>const WIDTH_IDS = {json.dumps(list(WIDTHS))};{PROBE}</script></body></html>")
            run = subprocess.run(
                [chrome(), "--headless=new", "--disable-gpu", "--no-first-run", "--no-default-browser-check", "--hide-scrollbars",
                 "--use-mock-keychain", "--force-prefers-reduced-motion", "--blink-settings=preferredColorScheme=1",  # 1: light, whatever the Mac uses
                 "--password-store=basic", "--disable-extensions",
                 f"--user-data-dir={d}/profile", "--window-size=2700,1000", "--virtual-time-budget=8000", "--dump-dom", probe.as_uri()],
                capture_output=True, text=True, timeout=90, check=False)
        m = re.search(r'<pre id="out">([^<]*)</pre>', run.stdout)
        self.assertTrue(m and m.group(1), f"no probe output; stderr: {run.stderr[-500:]}")
        self.got = json.loads(html.unescape(m.group(1)))
        for k in WIDTHS:
            self.assertNotIn("error", self.got[k], f"{k}: {self.got[k].get('error')}")
        per_line = {k: {"font": self.got[k]["font"]["plex"], "answer": max(self.got[k]["para"]["all"]), "answer_first": self.got[k]["para"]["lines"][0],
                        "pill": max(self.got[k]["owner"]["lines"]), "pill_first": self.got[k]["owner"]["lines"][0]} for k in WIDTHS}
        print("\nchars per line:", json.dumps(per_line), file=sys.stderr)

    def test_bar_one_is_first_full_width_44px_with_coloured_badge(self) -> None:
        uat = palette()[slot("uat")]
        for k, g in self.got.items():
            if k not in WIDTHS:
                continue
            self.assertTrue(g["top_el"], f"{k}: bar 1 is not the first element")
            self.assertEqual((g["bar"]["top"], g["bar"]["left"], g["bar"]["w"]), (0, 0, g["inner"]), k)
            self.assertTrue(40 <= g["bar"]["h"] <= 48, f"{k}: bar 1 is {g['bar']['h']} px high")
            self.assertEqual(g["badge_bg"], rgb(uat), k)
            self.assertEqual(g["bar_bg"], rgb("#f5efe7"), k)
            self.assertEqual(g["bar_ink"], rgb("#2b1c12"), k)
            self.assertEqual((g["bar_icon"], g["bar_name"]), ("U", "uat helper"), k)
            self.assertEqual(g["bar_transition"], "0s", f"{k}: reduced motion keeps a transition")

    def test_bar_two_is_the_thread_header_with_a_neutral_line_and_no_switch(self) -> None:
        uat = palette()[slot("uat")]
        for k in WIDTHS:
            g = self.got[k]
            self.assertLessEqual(abs(g["header"]["top"] - g["bar"]["bottom"]), 0.5, f"{k}: bar 2 is not under bar 1")
            self.assertEqual(g["header_line"], ["1px", rgb("#d8c9b4")], k)
            self.assertFalse(g["header_has_switch"], k)
            self.assertEqual(g["title"], "Week plan for uat", k)
            self.assertIn("notes", g["sub"], k)
            for part in ("project", "new_btn", "more_btn"):
                self.assertGreater(g[part]["w"], 0, f"{k}: {part} not shown")
            self.assertTrue(g["update_hidden"], k)
            self.assertEqual(g["bubble_bg"], ["rgba(0, 0, 0, 0)", "rgba(0, 0, 0, 0)"], f"{k}: body text on a colour")

    def test_centered_menu_without_page_scroll_down_to_320(self) -> None:
        for k in WIDTHS:
            g = self.got[k]
            self.assertEqual([t["aid"] for t in g["tabs"]], [a for a, _ in FIXTURE], k)
            self.assertEqual([t["selected"] for t in g["tabs"]], ["false", "false", "true", "false", "false"], k)
            self.assertEqual([t["label"] for t in g["tabs"]], [n for _, n in FIXTURE], f"{k}: a tab lost its accessible name")
            self.assertTrue(all(t["icon"] for t in g["tabs"]), k)
            self.assertTrue(g["closed"])
            self.assertTrue(all(t["label_w"] == 0 for t in g["tabs"]))
            self.assertAlmostEqual(g["strip"]["left"] + g["strip"]["w"] / 2, g["inner"] / 2, delta=1)
            self.assertLessEqual(g["page_scroll_w"], g["inner"], f"{k}: the page scrolls sideways")
            # #13125: the transcript pane itself must not scroll sideways (long URL, code line, table).
            es = g["events_scroll"]
            self.assertLessEqual(es["sw"], es["cw"], f"{k}: #events scrolls sideways: {es}")
            self.assertLessEqual(g["strip"]["right"], g["inner"], f"{k}: the strip leaves the window")
            self.assertIn('.ab-item[aria-checked="true"]::after', PAGE.read_text())

    def test_keyboard_moves_focus_along_the_choices_and_activation_switches(self) -> None:
        k = self.got["keys"]
        self.assertNotIn("error", k)
        self.assertEqual((k["start"], k["right"], k["end"], k["wrap"], k["still"]), ("uat", "other", "empty", "mock-a", "uat"))
        self.assertEqual((k["after"], k["focus"]), ("mock-a", "ab-current"), "activation must return focus to the button")
        self.assertTrue(k["closed"])
        self.assertEqual(k["tabindex"], [-1] * 5)
        color = rgb(palette()[slot("mock-a")])
        self.assertEqual(k["badge_bg"], color)
        self.assertEqual((k["bar_bg"], k["line"]), (rgb("#f5efe7"), rgb("#d8c9b4")))

    def test_the_column_spans_the_window_less_the_gutters_24px_on_phones_to_32px(self) -> None:
        # #13125: --gutter is clamp(24px, 7vw, 32px): 24 px at 320, 27.3 px at 390, 32 px from about 457 px up.
        for k in WIDTHS:
            g = self.got[k]
            side = min(max(24, 0.07 * g["inner"]), 32)
            self.assertAlmostEqual(g["side"], side, delta=0.1, msg=k)
            self.assertAlmostEqual(g["thread"]["left"], side, delta=0.5, msg=k)
            self.assertAlmostEqual(g["thread"]["w"], g["inner"] - 2 * side, delta=0.5, msg=k)
            for part in ("viz", "compose"):
                self.assertAlmostEqual(g[part]["w"], g["thread"]["w"], delta=1, msg=f"{k}: {part} is not the column width")
            self.assertAlmostEqual(g["drawer_inner"]["w"] - 2 * g["drawer_pad"], g["thread"]["w"], delta=1, msg=f"{k}: drawer")

    def test_answer_lines_and_the_owner_pill_hold_105_to_120_characters(self) -> None:
        # #12453: counted characters per rendered line, in IBM Plex Sans; at most 120 everywhere, at least 105
        # where the cap binds (1728 and 2560 px).
        for k in WIDTHS:
            g = self.got[k]
            p, o, t = g["para"], g["owner"], g["thread"]
            self.assertTrue(g["font"]["plex"], f"{k}: IBM Plex Sans did not load: {g['font']}")
            self.assertEqual((p["size"], p["align"]), ("17px", "left"), k)
            self.assertAlmostEqual(p["box"]["left"], t["left"], delta=0.5, msg=k)
            self.assertLessEqual(max(p["all"]), 120, f"{k}: an answer line holds {max(p['all'])} characters")
            self.assertLessEqual(max(o["lines"]), 120, f"{k}: a pill line holds {max(o['lines'])} characters")
            share = 0.92 if g["inner"] <= 640 else 0.85  # the phone rule is unchanged
            self.assertLessEqual(o["box"]["w"], share * t["w"] + 1, f"{k}: owner pill too wide")
            self.assertAlmostEqual(o["box"]["right"], t["right"], delta=1, msg=f"{k}: owner pill not right-aligned")
            if g["inner"] >= 1728:
                self.assertGreaterEqual(p["lines"][0], 105, f"{k}: answer line of {p['lines'][0]} characters")
                self.assertGreaterEqual(o["lines"][0], 105, f"{k}: pill line of {o['lines'][0]} characters")
                self.assertGreater(len(o["lines"]), 2, f"{k}: the owner message does not wrap")

    def test_the_cap_holds_while_streaming_and_after_a_failure_and_blocks_keep_the_column(self) -> None:
        # #12453: streamed text sits in .stream until the turn ends and after a failure; the bubble and a code
        # block in a rendered reply keep the full column.
        for k in ("w1728", "w2560"):
            s, g = self.got["stream_" + k], self.got[k]
            self.assertNotIn("error", s, f"{k}: {s.get('error')}")
            self.assertIn("streaming", s["streaming"]["cls"], k)
            self.assertEqual(s["failed"]["kids"], ["stream", "failure"], f"{k}: the failure event left no failure line")
            # #13125: a closed stream re-reads the saved turn; one the server still runs past the cap keeps its
            # streamed text and ends with the not-confirmed note.
            self.assertEqual(s["closed"]["kids"], ["stream"], f"{k}: the streamed text was replaced")
            self.assertTrue(s["fail_note"], f"{k}: the closed stream left no failure note")
            self.assertIn("Not confirmed: it is still running on the server", s["fail_text"], k)
            for state in ("streaming", "failed", "closed"):
                got = s[state]["lines"]
                self.assertLessEqual(max(got), 120, f"{k} {state}: a line holds {max(got)} characters")
                self.assertGreaterEqual(got[0], 105, f"{k} {state}: first line of {got[0]} characters")
                self.assertAlmostEqual(s[state]["w"], g["para"]["box"]["w"], delta=1, msg=f"{k} {state}: streamed text not capped")
                self.assertAlmostEqual(s[state]["bubble_w"], g["thread"]["w"], delta=1, msg=f"{k} {state}: the bubble is capped")
            self.assertIsNotNone(g["code"], f"{k}: no code block in the reply")
            self.assertAlmostEqual(g["code"]["w"], g["thread"]["w"], delta=1, msg=f"{k}: the code block is capped")


if __name__ == "__main__":
    unittest.main(verbosity=2)
