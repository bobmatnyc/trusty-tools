r"""GitHub ticket references as links: the decision row's detail text and "Last output", and "Show session" (#14611).

Why: a wrong link is worse than no link, and the pane and detail text are untrusted.
What: runs the page's real code under node, taken from the page by its BEGIN/END markers and function names, against a
small DOM with text nodes, event bubbling and replaceWith; the "more" reader runs the vendored Markdown renderer. No matching rule is asserted as a string in the source.
Test: tests/test_dashboard_ticket_links.py
"""
import json
import os
import re
import shutil
import subprocess
import unittest

from test_dashboard_live_progress import fn_src
from test_dashboard_progress import PAGES

DOM = r"""
class T { constructor(d) { this.nodeType = 3; this.data = String(d); this.parentNode = null; } get textContent() { return this.data; } }
class E {
  constructor(tag) { this.nodeType = 1; this.tagName = tag.toUpperCase(); this.className = ""; this.dataset = {}; this.style = {}; this.attrs = {}; this.on = {}; this.childNodes = []; this.parentNode = null;
    this.classList = { add: (c) => { this.className += " " + c; }, remove() {}, contains: (c) => this.className.split(" ").includes(c) }; }
  get children() { return this.childNodes.filter((c) => c.nodeType === 1); }
  get textContent() { return this.childNodes.map((c) => c.textContent).join(""); }
  set textContent(v) { this.replaceChildren(...(v === "" || v == null ? [] : [String(v)])); }
  appendChild(c) { if (c.parentNode) c.remove ? c.remove() : null; c.parentNode = this; this.childNodes.push(c); return c; }
  append(...cs) { cs.forEach((c) => { if (c.isFragment) c.childNodes.slice().forEach((x) => { x.parentNode = null; this.appendChild(x); }); else this.appendChild(typeof c === "string" ? new T(c) : c); }); }
  get isConnected() { let n = this; while (n.parentNode) n = n.parentNode; return n === document.body; }
  /* Enough of an HTML parser for what the vendored Markdown renderer emits. */
  set innerHTML(html) {
    this.replaceChildren(); let at = this; const plain = (t) => t.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, "&");
    for (const m of html.matchAll(/<(\/?)([a-z][a-z0-9]*)([^>]*)>|[^<]+/g)) {
      if (!m[2]) { at.append(plain(m[0])); continue; }
      if (m[1]) { at = at.parentNode; continue; }
      const n = new E(m[2]), href = /href="([^"]*)"/.exec(m[3]); if (href) n.href = plain(href[1]);
      at.append(n); if (!/^(?:br|hr)$/.test(m[2])) at = n;
    }
  }
  prepend(...cs) { const old = this.childNodes; this.childNodes = []; this.append(...cs); this.childNodes.push(...old); }
  replaceChildren(...cs) { this.childNodes.forEach((c) => { c.parentNode = null; }); this.childNodes = []; this.append(...cs); }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  getAttribute(k) { return k in this.attrs ? this.attrs[k] : null; }
  addEventListener(ev, f) { (this.on[ev] = this.on[ev] || []).push(f); }
  querySelectorAll() { return []; }
  find(pred, out = []) { if (pred(this)) out.push(this); this.children.forEach((c) => c.find(pred, out)); return out; }
  tags(t) { return this.find((n) => n.tagName === t.toUpperCase()); }
}
T.prototype.remove = E.prototype.remove = function () { const p = this.parentNode; if (p) { p.childNodes = p.childNodes.filter((x) => x !== this); this.parentNode = null; } };
T.prototype.replaceWith = E.prototype.replaceWith = function (...cs) {
  const p = this.parentNode, i = p.childNodes.indexOf(this), ns = cs.flatMap((c) => (typeof c === "string" ? [new T(c)] : c.isFragment ? c.childNodes : [c]));
  ns.forEach((n) => { n.parentNode = p; }); p.childNodes = p.childNodes.slice(0, i).concat(ns, p.childNodes.slice(i + 1)); this.parentNode = null;
};
/* A bubbling event, as the browser sends it; returns what a default action would see. */
const fire = (n, type) => { const ev = { type, target: n, stopped: false, defaultPrevented: false, stopPropagation() { this.stopped = true; }, preventDefault() { this.defaultPrevented = true; } };
  for (let x = n; x && !ev.stopped; x = x.parentNode) ((x.on && x.on[type]) || []).forEach((f) => f(ev)); return ev; };
const document = { body: new E("body"), createElement: (t) => new E(t), createTextNode: (d) => new T(d), createDocumentFragment: () => Object.assign(new E("#fragment"), { isFragment: true }) };
const window = { DocReader: { open() {}, openText() {} } }, location = { hash: "" };
const CFG = {}, SESSION = false, readOnly = false, db = null, $ = () => null;
let items = [], goals = [], priorities = [], sessions = [], fleet = null;
const ledgerGoals = () => [], gotoRef = () => {}, briefControl = () => {}, metaRow = () => el("div"), updatesBlock = () => {}, stepsBlock = () => {};
const markersOf = () => [], interactiveControl = () => {}, wontDoControl = () => {}, attachControl = () => {}, feedbackControl = () => {}, parkControl = () => {};
const stagingArea = () => ({ row: el("div"), msg: el("div"), count: () => 0, flush: async () => {} });
const rowClicks = [], answers = [];
const commitNow = (card, id, patch) => { answers.push([id, patch.answer]); return Promise.resolve(true); };
const shell = (it) => { const c = el("details", "item"), b = el("div", "body"); c.append(el("summary", null, it.title), b); c.addEventListener("click", () => rowClicks.push(it.id)); return [c, b]; };
const panes = {}, calls = [];
/* GET /api/projects answers with projectsReply(), which may throw as a dead server does. */
let projectsReply = () => { throw new TypeError("down"); }, projectsAsked = 0;
const fetch = async (url) => {
  if (url === "/api/projects") { projectsAsked++; const d = projectsReply(); return { ok: true, status: 200, json: async () => d }; }
  calls.push(url); const s = decodeURIComponent(/session=([^&]*)/.exec(url)[1]);
  return { ok: true, status: 200, json: async () => ({ lines: panes[s] || [], captured_at: new Date().toISOString(), truncated: false }) }; };
const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));
"""

HARNESS = r"""
let renders = 0;
const render = () => { renders++; };
/* acme/widgets has the session tm-widgets-1; other/tools and acme/tools share a repo name; localthing has no GitHub remote. */
const PROJECTS = { projects: [
  { id: "widgets", session_alias: "wid", owner: "acme", repo: "widgets", sessions: [{ name: "tm-widgets-1" }] },
  { id: "gadgets", owner: "acme", repo: "Gadgets", sessions: [{ name: "tm-gadgets-1" }, { name: "tm-both" }] },
  { id: "acme-project", owner: "acme", repo: "planner", sessions: [{ name: "tm-both" }] },
  { id: "tools-a", owner: "acme", repo: "tools", sessions: [] },
  { id: "tools-b", owner: "other", repo: "tools", sessions: [] },
  { id: "localthing", owner: null, repo: null, sessions: [{ name: "tm-localthing-1" }] },
  { id: "badname", owner: "acme/evil", repo: "x?y", sessions: [{ name: "tm-badname-1" }] }
], archived: [{ id: "attic", owner: "acme", repo: "attic" }] };
const load = (d) => window.onProjects(d === undefined ? PROJECTS : d);
const links = (root) => root.tags("a").map((a) => [a.textContent, a.title || "", a.href]);
const refsOf = (root) => links(root).filter((l) => l[1]).map((l) => l[1]);
const item = (o) => Object.assign({ id: "D01", kind: "question", status: "open", title: "Pick one", session: "tm-widgets-1", project: "widgets" }, o);
const detail = (text, o) => decisionDetail(item(Object.assign({ detail: text }, o)));
async function rowPane(lines, o) {
  const it = item(o); panes[it.session] = lines;
  const d = lastOutput(it); d.open = true; fire(d, "toggle"); await sleep(5); return d;
}
async function pagePane(name, lines) {
  panes[name] = lines; const c = paneControl(); c.sync({ sessions: { [name]: { managed: true } } });
  c.tags("select")[0].value = name; fire(c.tags("button").find((b) => b.textContent === "Show"), "click"); await sleep(5); return c;
}
const pre = (root) => root.tags("pre")[0];
/* The page's own 5 s tick, run for `ms` of page time. */
let skew = 0; const realNow = Date.now; Date.now = () => realNow() + skew;
async function pass(ms) { for (let t = 0; t < ms; t += 5000) { skew += 5000; pageTick(); await sleep(0); } }
/* The article the "more" reader shows for a node with that button. */
async function reader(root) { fire(root.tags("button").find((b) => b.textContent === "more"), "click"); await sleep(5); return article; }
let seq = 0;
/* One line in all three places: [detail, last output, show session] -> ticket titles, after checking the visible text. */
async function everywhere(text, o) {
  const d = detail(text, o), r = await rowPane([text], Object.assign({}, o, { id: "D" + ++seq })), s = await pagePane((o && o.session) || "tm-widgets-1", [text]);
  const shown = [d.textContent, pre(r).textContent, pre(s).textContent];
  shown.forEach((t) => { if (t !== text) throw new Error("visible text changed: " + JSON.stringify(t)); });
  return [refsOf(d), refsOf(pre(r)), refsOf(pre(s))];
}
"""


READER = r"""
const article = new E("article");
(() => {
  const $ = (id) => (id === "rd-md" ? article : new E("div")), root = new E("div"), location = { pathname: "", search: "" }, history = { pushState() {} };
  const LIBS = {}, loadScript = async () => {}, say = (t, m) => { throw new Error(m); }, noop = () => {};
  const mount = noop, shell = noop, editEnd = noop, curWidth = noop, rdSetTitle = noop, setDocId = noop, syncReset = noop, copyDecorate = noop, copyVis = noop, renderMermaid = noop;
  let seq = 0, current = null, source = "", docSha = "", fromList = false; const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;"), sanitize = (h) => h;
  window.marked = require(MARKED);
  %s
  window.DocReader.openText = openText;
})();
"""


def between(src, name):
    m = re.search(r"/\* BEGIN %s \*/(.*?)/\* END %s \*/" % (name, name), src, re.S)
    assert m, name + " block missing"
    return m.group(1)


def page_js(src):
    """The page's own code for the three places, plus its shared text helpers."""
    fns = ["el", "txt", "docAnchors", "docAnchor", "linkify", "linkPlain", "buildRefs", "addText", "addPlainText", "addPlain", "rich", "isArchItem",
           "docOf", "readerButton", "longField", "localPair", "planExtras", "renderQuestion", "stepMissing", "stepLabel", "errBox", "jumpToItem", "stepMap"]
    consts = [re.search(p, src).group(0) for p in (r"const ARCH_ROOT = .*", r"const refRows = .*", r"const refIds = .*", r"const nameToRef = .*", r"let refRe = null, .*")]
    hook = re.search(r'  let ticketSig = "";\n  window\.onProjects = .*?\n  };\n', src, re.S)
    assert hook, "onProjects missing"
    load = re.search(r"  async function ticketLoad\(\) \{\n.*?\n  }\n", src, re.S)
    blocks = [between(src, n) for n in ("linkSplit", "docPaths")] + consts + [between(src, n) for n in ("refMatches", "codeSplit", "codeBox", "longText", "planView", "paneTail", "decisionDetail")]
    tick = re.search(r"setInterval\((\(\) => \{ const n = Date\.now\(\); paneViews\..*), 5000\);", src)
    assert tick, "the 5 s tick is missing"
    marked = os.path.join(os.path.dirname(PAGES[0]), "vendor", "marked.umd.js")
    reader = "const MARKED = %s;\n" % json.dumps(marked) + READER % "\n".join([fn_src(src, n) for n in ("toHtml", "openText")] + [re.search(r"  async function paint\(title, md.*?\n  }\n", src, re.S).group(0)])
    stubs = "const progress = new Map(), optimisticSteps = new Map(), copyText = async () => {};\n"
    return DOM + stubs + "\n".join(blocks + [fn_src(src, n) for n in fns]) + "\n" + (load.group(0) if load else "") + hook.group(0).replace("if (db) render(true)", "render(true)") + HARNESS + reader + "const pageTick = %s;\n" % tick.group(1)


def run(page, body, timeout=30):
    js = page_js(open(page, encoding="utf-8").read()) + "\n(async () => {\n" + body + "\n})().catch((e) => { console.error(e); process.exit(1); });"
    r = subprocess.run(["node", "-e", js], capture_output=True, text=True, timeout=timeout)
    assert r.returncode == 0, r.stderr
    return json.loads(r.stdout)


@unittest.skipUnless(shutil.which("node"), "node not installed")
class TicketCase(unittest.TestCase):
    maxDiff = None

    def out(self, body, timeout=30):
        got = [run(p, body, timeout) for p in PAGES]
        self.assertTrue(all(g == got[0] for g in got))
        return got[0]

    def table(self, cases, opts=None, setup="load();"):
        """{text: titles} in the detail text, "Last output" and "Show session" alike."""
        got = self.out(setup + "const o = %s, out = []; for (const t of %s) out.push(await everywhere(t, o)); console.log(JSON.stringify(out));"
                       % (json.dumps(opts or {}), json.dumps(list(cases))))
        for (text, want), places in zip(cases.items(), got):
            for where, titles in zip(("detail", "last output", "show session"), places):
                with self.subTest(text=text, where=where):
                    self.assertEqual(titles, want)


class TestRules(TicketCase):
    def test_rule_1_full_url_links_to_itself_even_for_an_unregistered_repo(self):
        urls = ["https://github.com/example/thing/issues/7", "https://github.com/example/thing/pull/8", "https://github.com/example/thing/pull/8/files#diff-1"]
        text = "see %s, (%s) and %s." % tuple(urls)
        self.table({text: ["example/thing#7", "example/thing#8", "example/thing#8"]})
        got = self.out("const t = %s, d = detail(t), r = await rowPane([t]); console.log(JSON.stringify([links(d), links(pre(r))].map((l) => l.map((x) => [x[0], x[2]]))));" % json.dumps(text))
        self.assertEqual(got, [[[u, u] for u in urls]] * 2)

    def test_rule_2_owner_repo_links_only_when_registered(self):
        self.table({"acme/widgets#5 and (acme/gadgets#6)": ["acme/widgets#5", "acme/Gadgets#6"], "x/y#1": [], "example/thing#5 is not ours": [], "acme/attic#5": [],
                    "x/acme/widgets#5": [], "https://example.com/acme/widgets#5": []})

    def test_rule_3_a_named_project_links_to_its_repo(self):
        self.table({"gadgets #5": ["acme/Gadgets#5"], "the Gadgets issue #5": ["acme/Gadgets#5"], "gadgets ticket #5": ["acme/Gadgets#5"], "see gadgets PR #5.": ["acme/Gadgets#5"],
                    "acme/gadgets #5": ["acme/Gadgets#5"], "**gadgets** #5": ["acme/Gadgets#5"], "acme-project #5": ["acme/planner#5"], "planner #5": ["acme/planner#5"]})
        got = self.out('load(); console.log(JSON.stringify(refsOf(detail("wid #9", { project: "gadgets", session: "" }))));')
        self.assertEqual(got, ["acme/widgets#9"])   # the session alias names the project too

    def test_rule_3_an_ambiguous_or_unlinkable_name_never_falls_back_to_the_own_repo(self):
        self.table({"tools #5": [], "tools issue #5": [], "localthing #5": [], "attic #5": [], "example/thing #5": [], "badname #5": [],
                    "tools-b #5": ["other/tools#5"]})   # the alias is unique though the repo name is not

    def test_rule_3_a_github_url_or_an_at_name_names_the_repo_too(self):
        """Fails before the fix: the number after an unregistered repo's URL or @name linked to the decision's own repo."""
        names = ("https://github.com/example/thing", "http://www.github.com/example/thing/", "github.com/example/thing", "@example/thing", "**@example/thing**")
        self.table({t % n: [] for n in names for t in ("%s #5", "see %s issue #5")})
        self.table({"https://github.com/acme/gadgets #5": ["acme/Gadgets#5"], "github.com/acme/gadgets PR #5": ["acme/Gadgets#5"], "@acme/gadgets #5": ["acme/Gadgets#5"],
                    "@someone #5": ["acme/widgets#5"], "#4 #5": ["acme/widgets#4", "acme/widgets#5"], "gadgets #4 #5": ["acme/Gadgets#4", "acme/widgets#5"]})

    def test_rule_4_the_decisions_own_url_overrides_the_project_repo(self):
        for o in ({"links": ["https://github.com/example/thing/issues/7"]}, {"links": [{"label": "x", "url": "https://github.com/example/thing/pull/7"}]},
                  {"specs": [{"label": "x", "url": "https://github.com/example/thing/issues/7"}]}):
            got = self.out('load(); const o = %s; const r = await rowPane(["#7 and #8"], o); console.log(JSON.stringify([refsOf(detail("#7 and #8", o)), refsOf(pre(r))]));' % json.dumps(o))
            self.assertEqual(got, [["example/thing#7", "acme/widgets#8"]] * 2, o)
        got = self.out('load(); console.log(JSON.stringify(refsOf(detail("https://github.com/example/thing/issues/7\\nthen #7 and #70"))));')
        self.assertEqual(got, ["example/thing#7", "example/thing#7", "acme/widgets#70"])

    def test_rule_4_two_repos_for_one_number_is_no_link(self):
        o = json.dumps({"links": ["https://github.com/example/thing/issues/7", "https://github.com/acme/widgets/issues/7", "https://github.com/Acme/Widgets/issues/8", "https://github.com/acme/widgets/pull/8"]})
        got = self.out('load(); const o = %s; const r = await rowPane(["#7 #8 #9"], o); console.log(JSON.stringify([refsOf(detail("#7 #8 #9", o)), refsOf(pre(r))].map((l) => l.map((x) => x.toLowerCase()))));' % o)
        self.assertEqual(got, [["acme/widgets#8", "acme/widgets#9"]] * 2)

    def test_rule_4_does_not_reach_the_show_session_pane(self):
        got = self.out('load(); items = [item({ links: ["https://github.com/example/thing/issues/7"] })]; console.log(JSON.stringify(refsOf(pre(await pagePane("tm-widgets-1", ["#7"])))));')
        self.assertEqual(got, ["acme/widgets#7"])

    def test_rule_5_a_bare_number_links_to_the_project_repo(self):
        self.table({"#123": ["acme/widgets#123"], "fixes #1, (#2) and [#3]; \"#4\".": ["acme/widgets#%d" % n for n in (1, 2, 3, 4)], "trusty note: #5": ["acme/widgets#5"]})
        got = self.out('load(); console.log(JSON.stringify([links(detail("#12")), links(pre(await rowPane(["#12"])))]));')
        self.assertEqual(got, [[["#12", "acme/widgets#12", "https://github.com/acme/widgets/issues/12"]]] * 2)

    def test_one_line_at_a_time(self):
        """A project named at the end of one line says nothing about the number on the next."""
        got = self.out('load(); const t = ["about gadgets", "#5"]; console.log(JSON.stringify([refsOf(detail(t.join("\\n"))), refsOf(pre(await rowPane(t)))]));')
        self.assertEqual(got, [["acme/widgets#5"]] * 2)


class TestNeverLinked(TicketCase):
    def test_cut_or_lettered_numbers_boards_and_markup_stay_text(self):
        self.table({t: [] for t in ("#31\u2026", "#31...", "#12ab", "#12_3", "#12\u00e9", "#12.5", "#0", "#007", "#1234567890", "abc#12", "PR#12", "&#123;", "##12", "Project #45", "project #45", "Projects #45",
                                    "https://github.com/acme/widgets/issues/31\u2026", "https://github.com/acme/widgets/issues/31...", "https://github.com/acme/widgets/issues/31ab",
                                    "acme/widgets#31\u2026", "gadgets #31...", "javascript:alert(1)", "<a href=\"javascript:alert(1)\">x</a>", "<img src=x onerror=alert(1)>")})

    def test_a_cut_ticket_url_is_no_link_at_all(self):
        """The shared helper used to link the first digits of a cut URL in the detail text."""
        got = self.out('load(); const u = "https://github.com/acme/widgets/issues/31"; console.log(JSON.stringify([u + "...", u + "\\u2026", u + "ab"].map((t) => [links(detail(t)), detail(t).textContent === t])));')
        self.assertEqual(got, [[[], True]] * 3)

    def test_other_urls_and_lookalike_hosts_get_no_ticket_link(self):
        self.table({t: [] for t in ("https://example.com/page/#12", "http://github.com/acme/widgets/issues/5", "https://github.com.evil.example/acme/widgets/issues/5",
                                    "https://github.com@evil.example.com/acme/widgets/issues/5", "https://github.com/acme/../issues/5", "https://github.com/acme/widgets/issues/7/../evil", "https://github.com/acme/widgets/issues/7%31")})

    def test_markup_stays_text_beside_a_link(self):
        got = self.out('load(); const t = "<b>#5</b> <script>x</script>", d = detail(t), p = pre(await rowPane([t])); console.log(JSON.stringify([d, p].map((n) => [n.textContent === t, n.children.map((c) => c.tagName), refsOf(n)])));')
        self.assertEqual(got, [[True, ["A"], ["acme/widgets#5"]]] * 2)

    def test_unknown_ambiguous_or_non_github_project_links_no_bare_number(self):
        for o in ({"session": "tm-localthing-1", "project": "localthing"}, {"session": "tm-gone", "project": "unknown"}, {"session": "tm-gone", "project": "tools"},
                  {"session": "tm-both", "project": None}, {"session": "tm-badname-1", "project": "badname"}, {"session": "tm-gone", "project": "attic"}):
            self.table({"#5": []}, o)

    def test_no_session_and_a_project_that_disagrees_with_the_live_session_link_nothing(self):
        got = self.out('load(); console.log(JSON.stringify([refsOf(detail("#5", { session: null, project: undefined })), refsOf(detail("#5", { project: "gadgets" })), refsOf(pre(await rowPane(["#5"], { project: "gadgets" })))]));')
        self.assertEqual(got, [[], [], []])

    def test_hook_lines_link_no_bare_number_in_panes_only(self):
        for line in ("PreToolUse:Bash says: see #5", "trusty-mpm: denied, #5", "blocked by pm-guard (#5)"):
            got = self.out('load(); const t = %s, o = { links: ["https://github.com/example/thing/issues/5"] }; const p = [t + " gadgets #6 acme/widgets#7", "#8"];'
                           'console.log(JSON.stringify([refsOf(detail(t)), refsOf(pre(await rowPane(p, o))), refsOf(pre(await pagePane("tm-widgets-1", p)))]));' % json.dumps(line))
            self.assertEqual(got, [["acme/widgets#5"]] + [["acme/Gadgets#6", "acme/widgets#7", "acme/widgets#8"]] * 2, line)   # named references and the next line still link

    def test_a_wrapped_hook_message_covers_its_indented_lines(self):
        got = self.out('load(); console.log(JSON.stringify(refsOf(pre(await rowPane(["  - PreToolUse:Bash says: denied,", "     see #5", "     and #6", "  - done #7", "     more #8"])))));')
        self.assertEqual(got, ["acme/widgets#7", "acme/widgets#8"])

    def test_a_url_wrapped_inside_its_number_does_not_link(self):
        got = self.out('load(); const u = "https://github.com/acme/widgets/issues/146"; console.log(JSON.stringify([refsOf(pre(await rowPane([u, "11 more"]))), refsOf(pre(await rowPane([u, "more"], { id: "D02" })))]));')
        self.assertEqual(got, [[], ["acme/widgets#146"]])

    def test_a_wrapped_url_with_trailing_blanks_or_borders_does_not_link_in_the_panes(self):
        """Blanks or a box border after the URL hide no wrap in a pane; the detail text is not wrapped by a terminal, so there the URL links."""
        u = "https://github.com/acme/widgets/issues/146"
        cut = [[u + "   ", "11"], [u + "\t", "  11 more"], ["\u2502 " + u + " \u2502", "\u2502 11 \u2502"], ["| see " + u + " |", "| 11 |"], ["\u2502 a \u2502 " + u + " \u2502 b \u2502", "\u2502 \u2502 11 \u2502 \u2502"],
               ["\u2503" + u + " \u2503  ", "11"]]
        whole = [[u + "   ", "more"], ["\u2502 " + u + " \u2502", "\u2502 more 11 \u2502"], ["\u2502 " + u + " \u2502 b \u2502", "\u2502 \u2502 11 \u2502"], [u + " and", "11"], [u + "   "], [u, "-", "11"]]
        got = self.out("""load(); const out = []; for (const lines of %s) { const t = lines.join("\\n"), d = detail(t), r = pre(await rowPane(lines, { id: "D" + ++seq })), s = pre(await pagePane("tm-widgets-1", lines));
          out.push([[d, r, s].map((n) => links(n).length), [d, r, s].every((n) => n.textContent === t)]); } console.log(JSON.stringify(out));""" % json.dumps(cut + whole))
        self.assertEqual(got, [[[1, 0, 0], True]] * len(cut) + [[[1] * 3, True]] * len(whole))

    def test_a_url_at_a_line_end_in_the_detail_text_links_whatever_the_next_line_starts_with(self):
        """On the row and in the "more" reader. Fails before the fix: a digit there took the link away."""
        nexts = ["3 files changed", "2026-12-28 merged", "10:30 merged", "2. next", "12) next", "11"]
        got = self.out("""load(); const u = "https://github.com/acme/widgets/issues/146", out = []; for (const t of %s) {
          const d = detail("See " + u + "\\n" + t + "\\n\\nmore text"), a = await reader(d); out.push([d, a].map((n) => links(n))); } console.log(JSON.stringify(out));""" % json.dumps(nexts))
        u = "https://github.com/acme/widgets/issues/146"
        self.assertEqual(got, [[[[u, "acme/widgets#146", u]]] * 2] * len(nexts))


class TestLinks(TicketCase):
    def test_every_ticket_link_is_a_safe_new_tab_link_and_a_click_reaches_no_row_or_answer(self):
        got = self.out('''load();
        const it = item({ detail: "#5 https://github.com/example/thing/issues/6", options: [{ label: "Do #7", desc: "as in #8" }] });
        panes[it.session] = ["#9"]; const card = renderQuestion(it), lo = card.find((n) => n.className === "pane-last")[0];
        lo.open = true; fire(lo, "toggle"); await sleep(5);
        const as = card.tags("a"), evs = as.map((a) => fire(a, "click"));
        const buttons = card.tags("button"), opt = buttons.find((b) => b.className === "opt"), quiet = [rowClicks.length, answers.length, lo.open];
        fire(opt, "click");
        console.log(JSON.stringify([as.map((a) => [a.title, a.href.indexOf("https://github.com/") === 0, a.target, a.rel]), evs.map((e) => e.defaultPrevented), quiet, buttons.map((b) => b.tags("a").length), opt.textContent, answers]));''')
        ok = [True, "_blank", "noopener noreferrer"]
        self.assertEqual(sorted(got[0]), sorted([["acme/widgets#9"] + ok, ["acme/widgets#5"] + ok, ["example/thing#6"] + ok]))
        self.assertEqual(got[1], [False] * 3)   # the browser still follows the link
        self.assertEqual(got[2], [0, 0, True])
        self.assertEqual(set(got[3]), {0})   # no link inside any button
        self.assertEqual(got[4], "Do #7as in #8")
        self.assertEqual(got[5], [["D01", "Do #7"]])   # the control: an option click does answer

    def test_links_survive_a_rerender_and_a_refresh(self):
        got = self.out('''load(); const it = item({ detail: "#5" }); panes[it.session] = ["#9"];
        const one = renderQuestion(it), l1 = one.find((n) => n.className === "pane-last")[0]; l1.open = true; fire(l1, "toggle"); await sleep(5);
        const n = calls.length, two = renderQuestion(Object.assign({}, it)), a = refsOf(two);
        fire(two.find((x) => x.className.indexOf("pane-refresh") >= 0)[0], "click"); await sleep(5);
        console.log(JSON.stringify([a, n, refsOf(two), calls.length, pre(two).textContent]));''')
        self.assertEqual(got, [["acme/widgets#9", "acme/widgets#5"], 1, ["acme/widgets#9", "acme/widgets#5"], 2, "#9"])

    def test_detail_links_after_the_session_has_ended(self):
        got = self.out('load(); fleet = { sessions: {} }; console.log(JSON.stringify(refsOf(detail("#5", { session: "tm-widgets-9" }))));')
        self.assertEqual(got, ["acme/widgets#5"])

    def test_a_session_doc_id_resolves_to_its_live_session(self):
        got = self.out('load(); sessions = [{ id: "S0a", name: "tm-widgets-1" }]; console.log(JSON.stringify(refsOf(detail("#5", { session: "S0a", project: "S0a" }))));')
        self.assertEqual(got, ["acme/widgets#5"])


class TestProjectsLoad(TicketCase):
    def test_before_or_without_projects_only_urls_and_stored_urls_link(self):
        body = '''%s const o = { links: ["https://github.com/example/thing/issues/7"] }, t = "#5 #7 gadgets #8 acme/widgets#9 https://github.com/acme/widgets/issues/3";
        console.log(JSON.stringify([detail(t, o).textContent === t, refsOf(detail(t, o)), refsOf(pre(await rowPane([t], o))), refsOf(pre(await pagePane("tm-widgets-1", [t])))]));'''
        for setup in ("", "load({ docs: [] });", "load({ projects: [], registry_error: 'x' });", "load(null);"):
            got = self.out(body % setup)
            self.assertEqual(got[:1] + got[3:], [True, ["acme/widgets#3"]], setup)
            self.assertEqual(got[1], ["example/thing#7", "acme/widgets#3"], setup)
            self.assertEqual(got[1], got[2], setup)

    def test_a_late_load_links_open_panes_and_asks_for_one_rebuild(self):
        got = self.out('''const r = await rowPane(["#5"]), s = await pagePane("tm-widgets-1", ["#6"]), before = [refsOf(pre(r)), refsOf(pre(s)), ticketSig], n = calls.length;
        load(); const after = [refsOf(pre(r)), refsOf(pre(s)), renders]; load(); console.log(JSON.stringify([before, after, renders, ticketSig !== before[2], calls.length - n]));''')
        self.assertEqual(got, [[[], [], ""], [["acme/widgets#5"], ["acme/widgets#6"], 1], 1, True, 0])

    def test_a_session_that_started_after_the_page_loaded_links_without_the_projects_view(self):
        """Fails before the fix: nothing asked for the projects again, so "#5" stayed text."""
        got = self.out("""load(); const old = JSON.parse(JSON.stringify(PROJECTS)), now = JSON.parse(JSON.stringify(PROJECTS)); now.projects[0].sessions.push({ name: "tm-widgets-2" });
        let ready = false; projectsReply = () => (ready ? now : old);   // the server's own answer is up to 10 s old
        const s = await pagePane("tm-widgets-2", ["#5"]), r = await rowPane(["#6"], { id: "D03", session: "tm-widgets-2", project: null }); document.body.append(s, r);
        const first = [refsOf(pre(s)), refsOf(pre(r)), projectsAsked]; ready = true; await pass(30000);
        const then = [refsOf(pre(s)), refsOf(pre(r)), pre(s).textContent, renders]; const n = projectsAsked; await pass(3600000);
        console.log(JSON.stringify([first, then, n <= 3, projectsAsked === n]));""")
        self.assertEqual(got, [[[], [], 1], [["acme/widgets#5"], ["acme/widgets#6"], "#5", 2], True, True])

    def test_an_unmatched_session_asks_a_bounded_number_of_times(self):
        got = self.out("""load(); projectsReply = () => PROJECTS; const s = await pagePane("tm-stranger", ["#5"]); document.body.append(s);
        const known = await pagePane("tm-widgets-1", ["#5"]), local = await pagePane("tm-localthing-1", ["#5"]); document.body.append(known, local);
        const start = projectsAsked; await pass(3600000); const idle = projectsAsked, btn = s.find((x) => x.className.indexOf("pane-refresh") >= 0)[0];
        for (let i = 0; i < 60; i++) { fire(btn, "click"); await sleep(0); fire(btn, "click"); await pass(60000); }
        console.log(JSON.stringify([start, idle, projectsAsked - idle, refsOf(pre(s)), renders]));""")
        self.assertEqual(got[:2] + got[3:], [1, 4, [], 1])   # at 0, 15 s, 1 min and 5 min; a session that is known, with or without a GitHub repo, never asks
        self.assertEqual(got[2], 12)   # one hour of Refresh twice a minute: one request per 5 min

    def test_a_failed_first_load_recovers_by_itself(self):
        """Fails before the fix: the detail text and the panes had no projects until the owner opened the Projects view."""
        got = self.out("""const s = await pagePane("tm-widgets-1", ["#5"]); document.body.append(s); const none = refsOf(detail("#6")); await pass(60000); const down = projectsAsked;
        projectsReply = () => ({ projects: [], registry_error: "unreadable" }); await pass(300000); const unread = [projectsAsked, renders];
        projectsReply = () => PROJECTS; await pass(300000); const n = projectsAsked, up = [refsOf(pre(s)), refsOf(detail("#6")), renders];
        projectsReply = () => ({ projects: [], registry_error: "unreadable" }); await pass(3600000); window.onProjects(projectsReply());
        console.log(JSON.stringify([none, down, unread, up, projectsAsked - n, refsOf(detail("#6"))]));""")
        self.assertEqual(got[0], [])
        self.assertLessEqual(got[1], 2)
        self.assertEqual(got[2][1], 0)
        self.assertEqual(got[3:], [[["acme/widgets#5"], ["acme/widgets#6"], 1], 0, ["acme/widgets#6"]])   # then no more requests, and an unreadable registry keeps the last answer

    def test_the_projects_loader_hands_over_a_good_answer_and_never_a_failed_one(self):
        for page in PAGES:
            src = open(page, encoding="utf-8").read()
            nav = between(src, "projectsNav")
            m = re.search(r"  async function load\(\) \{.*?\n  }\n", nav, re.S)
            js = """const seen = [], window = { onProjects: (d) => { seen.push(d.projects.length); throw new Error("paint"); } }, detail = () => {}, render = () => {}; let data = null, busy = false, again = false, at = 0, fails = 0;
            process.on("uncaughtException", () => {}); const fail = () => { fails++; }; let fetch;
            """ + m.group(0) + """
            (async () => { const tick = () => new Promise((ok) => setTimeout(ok, 5));
              fetch = async () => { throw new TypeError("down"); }; await load(); await tick();
              fetch = async () => ({ ok: false, status: 500 }); await load(); await tick();
              fetch = async () => ({ ok: true, status: 200, json: async () => ({ docs: [] }) }); await load(); await tick(); const bad = [seen.length, fails];
              fetch = async () => ({ ok: true, status: 200, json: async () => ({ projects: [1, 2] }) }); await load(); await tick();
              console.log(JSON.stringify([bad, seen, fails])); })();"""
            r = subprocess.run(["node", "-e", js], capture_output=True, text=True, timeout=30)
            self.assertEqual((r.returncode, r.stderr), (0, ""))
            self.assertEqual(json.loads(r.stdout), [[0, 3], [2], 3])   # a paint error in the consumer is not a failed load

    def test_the_decision_list_is_rebuilt_when_the_projects_change(self):
        """The listSkip key of the asks list holds the projects signature, so a data refresh after a late load is not skipped."""
        for page in PAGES:
            src = open(page, encoding="utf-8").read()
            key = re.search(r'want\("asks", (J\(.*?\)), renderAsks\);', src).group(1)
            js = "const J = (...a) => JSON.stringify(a), items = [], questions = [], goals = [], sessions = [], fleet = null, prog = []; const k = (ticketSig) => %s; console.log(k('a') !== k('b'));" % key
            self.assertEqual(subprocess.run(["node", "-e", js], capture_output=True, text=True, timeout=30).stdout.strip(), "true")


class TestSharedHelpers(TicketCase):
    def test_existing_detail_links_still_work_beside_ticket_links(self):
        got = self.out('''load(); items = [{ id: "D02" }]; sessions = [{ id: "S01", name: "gadgets" }]; buildRefs();
        const t = "D02 and gadgets #5, acme/gadgets#6 https://example.com/x docs/a/plan.md `#7` #8", d = detail(t, { session: "tm-architect", project: "widgets" });
        console.log(JSON.stringify(d.tags("a").map((a) => [a.textContent, a.className, a.href, a.title || "", a.rel || ""])));''')
        tk = lambda text, repo, n: [text, "", "https://github.com/%s/issues/%d" % (repo, n), "%s#%d" % (repo, n), "noopener noreferrer"]
        self.assertEqual(got, [["D02", "xref", "#D02", "", ""], ["gadgets", "xref", "#S01", "", ""], tk("#5", "acme/Gadgets", 5), ["gadgets", "xref", "#S01", "", ""], tk("#6", "acme/Gadgets", 6),
                               ["https://example.com/x", "", "https://example.com/x", "", "noopener"], ["plan", "doc-link", "#doc/architect/docs/a/plan.md", "architect/docs/a/plan.md", ""],
                               ["Edit", "doc-edit", "#edit/architect/docs/a/plan.md", "Edit architect/docs/a/plan.md", ""], tk("#8", "acme/widgets", 8)])

    def test_code_names_the_project_but_holds_no_link(self):
        got = self.out('load(); const d = detail("`gadgets` #5 and `#6`\\n```\\n#7\\n```\\n#8"); console.log(JSON.stringify([refsOf(d), d.tags("code").map((c) => [c.textContent, c.tags("a").length])]));')
        self.assertEqual(got, [["acme/Gadgets#5", "acme/widgets#8"], [["gadgets", 0], ["#6", 0], ["#7", 0]]])

    def test_other_fields_with_the_shared_helpers_get_no_ticket_links(self):
        got = self.out('''load(); const t = "#5 acme/widgets#6 gadgets #7 https://github.com/acme/widgets/issues/8 https://github.com/acme/widgets/issues/9...";
        const shape = (n) => n.tags("a").map((a) => [a.textContent, a.title || "", a.rel, Object.keys(a.on).length]);
        console.log(JSON.stringify([rich("span", null, t), linkify(el("p"), t), longField(el("p"), t), addText(el("p"), t)].map((n) => [n.textContent === t, shape(n)])));''')
        plain = ["https://github.com/acme/widgets/issues/8", "", "noopener", 0], ["https://github.com/acme/widgets/issues/9", "", "noopener", 0]
        self.assertEqual(got, [[True, []], [True, list(plain)], [True, list(plain)], [True, []]])

    def test_titles_options_plans_and_blocker_details_get_no_ticket_links(self):
        got = self.out('''load(); const card = renderQuestion(item({ title: "About #5", options: [{ label: "#6", desc: "#7" }], plan: [{ title: "#8", detail: "#9" }], links: [{ label: "#10", url: "https://example.com/x" }] }));
        console.log(JSON.stringify(refsOf(card)));''')
        self.assertEqual(got, [])
        for page in PAGES:   # the detail hook is the decision row's alone
            src = open(page, encoding="utf-8").read()
            self.assertEqual([n for n in ("renderQuestion", "renderAction", "renderAnswered", "renderTask", "renderDone", "renderQuestionDoc") if "decisionDetail(" in fn_src(src, n)], ["renderQuestion"])

    def test_an_excerpt_cut_inside_a_number_does_not_link_the_first_digits(self):
        got = self.out('''load(); const pad = "word " + "x".repeat(271), mk = (tail) => detail(pad + tail + " " + "end ".repeat(200));
        const cut = mk(",#14611"), whole = detail("See #12\\n\\nmore"), dots = detail("See #31...\\n\\nmore"), cutUrl = detail("word " + "x".repeat(200) + ",".repeat(34) + "https://github.com/acme/widgets/issues/14611 " + "end ".repeat(200));
        console.log(JSON.stringify([cut, whole, dots, cutUrl].map((d) => [refsOf(d), links(d).length, /\\u2026(more)?$/.test(d.textContent), d.textContent.slice(-12)])));''')
        self.assertEqual([g[:3] for g in got], [[[], 0, True], [["acme/widgets#12"], 1, True], [[], 0, True], [[], 0, True]], got)
        self.assertRegex(got[0][3], r"#14 \u2026more$")
        self.assertRegex(got[3][3], r"/14 \u2026more$")


class TestReader(TicketCase):
    """The "more" reader of a decision's detail. Fails before the fix: it linked nothing but full URLs."""
    LONG = ("First line #1.\n\nSecond: acme/gadgets#2, **gadgets** #3, x/y#4, #5\u2026 and https://github.com/example/thing/issues/7 then #7\nsee https://github.com/acme/widgets/issues/31ab\n\n"
            "- item #8\n- gadgets\n- #9 `#10`\n\n```\n#11\n```\n\n| a | b |\n|---|---|\n| gadgets | #12 |\n\n[see #13](https://example.com/x) https://github.com/acme/widgets/issues/146  \n11")

    def test_the_reader_links_by_the_same_rules_as_the_row(self):
        got = self.out("""load(); const d = detail(%s), a = await reader(d), row = refsOf(d); const as = a.tags("a").filter((x) => x.title);
        fire(as[0], "click"); console.log(JSON.stringify([row, refsOf(a), as.every((x) => x.href.indexOf("https://github.com/") === 0 && x.target === "_blank" && x.rel === "noopener noreferrer"), a.tags("a").filter((x) => !x.title).map((x) => x.textContent), a.tags("code").map((c) => c.tags("a").length)]));""" % json.dumps(self.LONG))
        self.assertEqual(got[0], ["acme/widgets#1"])
        self.assertEqual(got[1], ["acme/widgets#1", "acme/Gadgets#2", "acme/Gadgets#3", "example/thing#7", "example/thing#7", "acme/widgets#8", "acme/widgets#9", "acme/widgets#12", "acme/widgets#146"])
        self.assertEqual(got[2:], [True, ["see #13"], [0, 0]])

    def test_the_reader_keeps_the_text_and_uses_the_projects_known_when_it_opens(self):
        got = self.out("""const t = %s, d = detail(t); load(); const a = await reader(d), text = a.textContent, n = refsOf(a).length; const p = longField(el("p"), t); const b = await reader(p);
        console.log(JSON.stringify([n, text === b.textContent, refsOf(b), b.tags("a").map((x) => x.textContent)]));""" % json.dumps(self.LONG))
        self.assertEqual(got[:3], [9, True, []])   # another field's text in the same reader gets no ticket links ...
        self.assertEqual(got[3], ["https://github.com/example/thing/issues/7", "https://github.com/acme/widgets/issues/31ab", "see #13", "https://github.com/acme/widgets/issues/146"])   # ... and keeps its own


class TestLongText(TicketCase):
    """Text up to the server's 1 MB limit. The limit here is completion within a wide timeout, never a speed. Fails before the fix: a RangeError, or minutes of work."""

    def long(self, unit, check, wrap="%s"):
        body = """load(); const line = %s.repeat(Math.floor(936000 / %d)), text = %s.replace("%%s", () => line);
        const huge = item({ id: "D02", detail: text }), rows = [huge, item({ detail: "#5" })].map(renderQuestion), d = rows[0].find((n) => n.className === "detail")[0];
        const r = pre(await rowPane(text.split("\\n"), { id: "D03" })), s = pre(await pagePane("tm-widgets-1", text.split("\\n"))), bare = (t) => t.replace(/```\\n?|\\n```|\\n/g, "");
        const cut = d.childNodes.filter((c) => c.className !== "codebox codeblock").map((c) => c.textContent).join("");
        console.log(JSON.stringify([refsOf(rows[1]), r.textContent === text, s.textContent === text, refsOf(r).length, refsOf(d).length, cut.indexOf(line.trim().slice(-20000)) >= 0 || bare(d.textContent.replace(/Copy/g, "")).indexOf(bare(line).slice(-20000)) >= 0, line.length]));""" % (json.dumps(unit), len(unit), json.dumps(wrap))
        got = self.out(body, timeout=90)
        self.assertEqual(got[:3] + got[5:6], [["acme/widgets#5"], True, True, True], unit)
        self.assertGreater(got[6], 930000)
        check(got[3], got[4])

    def test_a_line_of_references_beside_a_fence_renders_whole(self):
        n = 936000 // 3
        self.long("#1 ", lambda pane, row: self.assertEqual((pane, row), (n, n)), "```\nx\n```\n%s")

    def test_a_line_of_references_inside_a_fence_renders_whole(self):
        self.long("#1 ", lambda pane, row: self.assertEqual((pane, row), (936000 // 3, 0)), "```\n%s\n```")

    def test_other_long_lines_render_whole(self):
        for unit, wrap in (("a", "```\nx\n```\ndocs/x.md %s #5"), (".", "```\nx\n```\nhttps://example.com/%sx #5"), ("/a", "```\nx\n```\nhttps://github.com/acme/widgets/issues/5%s"), ("gadgets #5 | ", "```\nx\n```\n%s"),
                           ("https://github.com/acme/widgets/issues/1 | ", "```\nx\n```\n%s"), ("#1\n\n", "```\n%s\n```")):
            with self.subTest(unit=unit):
                self.long(unit, lambda pane, row: self.assertGreater(pane, 0), wrap)

    def test_an_open_fence_before_a_long_blank_run_renders(self):
        got = self.out('load(); const d = detail("```" + " ".repeat(900000) + "x #5"); console.log(JSON.stringify([refsOf(d), d.textContent.length]));', timeout=90)
        self.assertEqual(got, [["acme/widgets#5"], 900011])

    def test_the_shared_text_helpers_split_as_before(self):
        """The regexes made linear for long lines accept the same text."""
        got = self.out("""const t = ["https://a.b/c...;x, https://a.b/d.,;: y", "x docs/a.md b.md.md, (docs/c.mdx) docs/d.md/e docs/f.md?x.md architect/docs/g.md"], f = ["``` sh\\nls\\n``` a ```\\t\\tb ``` ```   ``` `c`", "``` \\n\\nx\\n ``` y\\n\\nz", "```a\\n\\nb```\\n```c\\n \\nd", "a\\n\\nb"];
        console.log(JSON.stringify([t.map((s) => linkSplit(s)), docPathSplit(t[1], true, "").map((d) => (d.doc ? d.doc.path : null)), f.map(codeSplit), f.map(firstPara)]));""")
        self.assertEqual(got[0][0], [{"t": "https://a.b/c...;x", "href": "https://a.b/c...;x"}, {"t": ", "}, {"t": "https://a.b/d", "href": "https://a.b/d"}, {"t": ".,;: y"}])
        self.assertEqual(got[1], [None, "docs/a.md", None, "docs/f.md?x.md", None, "docs/g.md"])
        self.assertEqual(got[2][0], [{"code": "ls", "block": True}, {"t": " a "}, {"code": "b ", "block": True}, {"t": " ```   ``` "}, {"code": "c", "block": False}])
        self.assertEqual(got[3], ["``` sh\nls\n``` a ```\t\tb ``` ```   ``` `c`", "``` \n\nx\n ``` y", "```a\n\nb```\n```c\n \nd", "a"])


class TestStringLinks(TicketCase):
    def test_plain_url_strings_show_in_the_linked_row(self):
        """Fails before #14611: linkTarget dropped every entry that is not an object."""
        got = self.out('''load(); const card = renderQuestion(item({ links: ["https://github.com/acme/widgets/issues/7", "https://example.com/x", { label: "Obj", url: "https://example.com/y" }] }));
        const row = card.find((n) => n.className === "plan-links")[0]; console.log(JSON.stringify([row.textContent, row.tags("a").map((a) => [a.href, a.target, a.rel])]));''')
        self.assertEqual(got[0], "Linked:https://github.com/acme/widgets/issues/7https://example.com/xObj")
        self.assertEqual(got[1], [[u, "_blank", "noopener"] for u in ("https://github.com/acme/widgets/issues/7", "https://example.com/x", "https://example.com/y")])

    def test_unsafe_or_empty_strings_never_become_a_link(self):
        bad = ["javascript:alert(1)", " JavaScript:alert(1)", "data:text/html,x", "//evil.example/x", "vbscript:x", "file:///etc/passwd", "https://a b", "D04", "", "local/briefs/../x", None, 7]
        got = self.out('console.log(JSON.stringify([%s.map((l) => linkTarget(l, new Set(["D04"]))), renderQuestion(item({ links: %s })).find((n) => n.className === "plan-links").length]));' % (json.dumps(bad), json.dumps(bad)))
        self.assertEqual(got, [[None] * len(bad), 0])


if __name__ == "__main__":
    unittest.main()
