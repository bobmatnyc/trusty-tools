"""Element-finding benchmark: page_read and page_find against the CDP accessibility tree (#11358).

Why: page_read is the agent's way to find an element, and its output is what the agent pays for in tokens.
The CDP accessibility tree is the baseline it replaces, so each hard case records whether both find the
target and how many bytes each read costs.
What: loads each fixture from disk in headless Chromium, injects the shipped extension/pages_read.js, and
for every named target records found or missed by `TrustyPageRead.pageRead`, by `pageFind`, and by
`Accessibility.getFullAXTree` (one call per frame), plus the compact-JSON byte size of each read. A target
counts as found ("yes") when exactly one entry carries its name and, for a row target, sits in that row; an
exact match wins over a substring match, and a lone substring match reads "partial" with the name it had.
The results print as a markdown table at module teardown (run with -s). The numbers are recorded, not
gated: a miss is a table cell, and only a harness error (a fixture that fails to load, a read that returns
an error, a CDP call that fails) fails a test. page_read byte counts vary by a few bytes per run, since a
ref carries a random epoch.
Run: python3 -m pytest -s crates/trusty-browser/tests/extension/test_element_finding.py
Test: `test_targets_are_measured`, `test_rerender_is_measured`,
`test_stale_node_verdict_raises_unexpected_cdp_errors`, `test_stale_node_verdict_records_the_stale_node_refusal`.
"""

import json
import re
from dataclasses import dataclass
from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

HERE = Path(__file__).resolve().parent
SCRIPT = HERE.parents[1] / "extension" / "pages_read.js"
FIXTURES = HERE / "fixtures"
ROWS = []


@dataclass(frozen=True)
class Target:
    name: str
    row: str | None = None

    def label(self):
        return f"{self.name} (row {self.row})" if self.row else self.name


CASES = {
    # clickables.html is #11359's fixture, reused for the `div onclick` case.
    "clickables.html": [Target("Onclick div"), Target("Tab stop div"), Target("Pointer card"),
                        Target("Pointer span")],
    "dropdown.html": [Target("Fruit"), Target("Banana"), Target("Choose color"), Target("Green")],
    "table_rows.html": [Target("Edit", "Bob"), Target("Delete", "Carol"), Target("Edit")],
    "shadow_iframe.html": [Target("Light button"), Target("Shadow save"), Target("Shadow search"),
                           Target("Closed shadow button"), Target("Frame submit"), Target("Frame link"),
                           Target("Frame shadow button")],
}


def size(value):
    """UTF-8 bytes of `value` as compact JSON, the form JSON.stringify sends over the wire."""
    return len(json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode())


def pick(items, name, key):
    """The items whose `key(item)` contains `name` (case-insensitive); exact matches win when any exist."""
    folded = name.casefold()
    hits = [item for item in items if folded in (key(item) or "").casefold()]
    exact = [item for item in hits if (key(item) or "").casefold() == folded]
    return exact or hits


def verdict(hits, name, key, kind):
    """"no", "ambiguous (n: kinds)", "yes (kind)" for one exact match, or "partial (kind: 'its name')"."""
    if not hits:
        return "no"
    if len(hits) > 1:
        return f"ambiguous ({len(hits)}: {', '.join(sorted({kind(hit) for hit in hits}))})"
    got = key(hits[0]) or ""
    if got.casefold() == name.casefold():
        return f"yes ({kind(hits[0])})"
    return f"partial ({kind(hits[0])}: '{got[:40]}')"


def entry_kind(entry):
    return entry["role"] + ("/" + entry["hint"] if "hint" in entry else "")


class AxTree:
    """Every frame's full accessibility tree, flattened, with parent and child links for the row filter."""

    def __init__(self, cdp):
        frames, stack = [], [cdp.send("Page.getFrameTree")["frameTree"]]
        while stack:
            node = stack.pop()
            frames.append(node["frame"]["id"])
            stack.extend(node.get("childFrames", []))
        self.reads = [cdp.send("Accessibility.getFullAXTree", {"frameId": frame}) for frame in frames]
        self.bytes = sum(size(read) for read in self.reads)
        self.nodes = {}
        for index, read in enumerate(self.reads):
            for node in read["nodes"]:
                self.nodes[(index, node["nodeId"])] = (index, node)

    @staticmethod
    def name(item):
        return item[1].get("name", {}).get("value", "")

    def ancestors(self, item):
        index, node = item
        while node.get("parentId") is not None and (index, node["parentId"]) in self.nodes:
            index, node = self.nodes[(index, node["parentId"])]
            yield index, node

    def find(self, target):
        live = [item for item in self.nodes.values() if not item[1].get("ignored")]
        hits = pick(live, target.name, self.name)
        if target.row:
            # Chromium leaves a table row's own name empty, so the row is identified by its cells' names.
            hits = [item for item in hits if any(
                self.role(row) == "row" and target.row.casefold() in self.text(row).casefold()
                for row in self.ancestors(item))]
        # A control's text runs (StaticText, InlineTextBox) repeat its name; keep the outermost hit.
        keys = {id(item[1]) for item in hits}
        hits = [item for item in hits if not any(id(node) in keys for _, node in self.ancestors(item))]
        return verdict(hits, target.name, self.name, self.role)

    @staticmethod
    def role(item):
        return item[1].get("role", {}).get("value", "?")

    def text(self, item):
        """The names of `item` and every node below it, space-joined."""
        index, node = item
        names = [self.name(item)]
        for child in node.get("childIds", []):
            if (index, child) in self.nodes:
                names.append(self.text(self.nodes[(index, child)]))
        return " ".join(names)


def page_read(tab):
    result = tab.evaluate("() => TrustyPageRead.pageRead(512, {})")
    assert "error" not in result, result
    return result


def page_find(tab, target):
    options = {"name": target.name, "limit": 50}
    if target.row:
        options["text"] = target.row
    result = tab.evaluate("options => TrustyPageRead.pageFind(options)", options)
    assert "error" not in result, result
    return result


def read_verdict(read, target):
    return entries_verdict(read["elements"], target)


def entries_verdict(entries, target):
    """The verdict over page_read elements or page_find matches."""
    hits = pick(entries, target.name, lambda entry: entry["name"])
    return verdict(hits, target.name, lambda entry: entry["name"], entry_kind)


def record(*row):
    """One table row: fixture, target, the three verdicts, then the three byte sizes."""
    assert len(row) == 8, row
    ROWS.append(row)


@pytest.fixture(scope="module", autouse=True)
def table():
    yield
    if not ROWS:
        return
    head = ("fixture", "target", "found(page_read)", "found(page_find)", "found(AX tree)",
            "bytes(page_read)", "bytes(page_find)", "bytes(AX tree)")
    lines = ["| " + " | ".join(head) + " |", "|" + "---|" * len(head)]
    lines += ["| " + " | ".join(str(cell) for cell in row) + " |" for row in ROWS]
    print("\n\n" + "\n".join(lines))


@pytest.fixture(scope="module")
def browser():
    with sync_api.sync_playwright() as driver:
        launched = driver.chromium.launch(args=with_keychain())
        try:
            yield launched
        finally:
            launched.close()


@pytest.fixture
def open_fixture(browser):
    pages = []

    def load(name):
        path = FIXTURES / name
        assert path.is_file(), path
        page = browser.new_page(viewport={"width": 1280, "height": 720})
        pages.append(page)
        response = page.goto(path.as_uri())
        assert response is None or response.ok, name
        page.add_script_tag(path=str(SCRIPT))
        return page, page.context.new_cdp_session(page)

    yield load
    for page in pages:
        page.close()


@pytest.mark.parametrize("fixture", sorted(CASES))
def test_targets_are_measured(open_fixture, fixture):
    tab, cdp = open_fixture(fixture)
    read, ax = page_read(tab), AxTree(cdp)
    for target in CASES[fixture]:
        found = page_find(tab, target)
        record(fixture, target.label(), read_verdict(read, target), entries_verdict(found["matches"], target),
               ax.find(target), size(read), size(found), ax.bytes)


def test_rerender_is_measured(open_fixture):
    tab, cdp = open_fixture("spa_rerender.html")
    save = Target("Save")
    before, ax_before = page_read(tab), AxTree(cdp)
    old_ref = next(entry["ref"] for entry in before["elements"] if entry["name"] == "Save")
    old_node = next(item[1]["backendDOMNodeId"] for item in ax_before.nodes.values()
                    if AxTree.name(item) == "Save" and AxTree.role(item) == "button")
    tab.evaluate("() => rerender()")
    after, ax_after = page_read(tab), AxTree(cdp)
    found = page_find(tab, save)
    record("spa_rerender.html", "Save (after re-render)", read_verdict(after, save),
           entries_verdict(found["matches"], save),
           ax_after.find(save), size(after), size(found), ax_after.bytes)
    # The pre-render handle: page_read (scope_ref) and page_find (within_ref) answer StaleElement for a ref
    # whose element is gone; a CDP backend node id may still resolve, to a node no longer in the document.
    # "yes" means the stale handle is refused rather than resolved.
    stale_read = tab.evaluate("ref => TrustyPageRead.pageRead(512, {scope_ref: ref})", old_ref)
    stale = tab.evaluate("ref => TrustyPageRead.pageFind({within_ref: ref})", old_ref)
    read_stale, find_stale = ("yes (StaleElement)" if r.get("error") == "StaleElement" else "no (resolves)"
                              for r in (stale_read, stale))
    record("spa_rerender.html", "stale pre-render Save handle", read_stale, find_stale,
           stale_node_verdict(cdp, old_node), size(stale_read), size(stale), ax_before.bytes)


def stale_node_verdict(cdp, backend_node_id):
    """The AX-tree cell for a pre-render backend node id: refused, or what it resolves to.

    Only DOM.resolveNode's "No node with given id" refusal is a data cell; any other CDP error propagates
    and fails the test as a harness error.
    """
    try:
        handle = cdp.send("DOM.resolveNode", {"backendNodeId": backend_node_id})["object"]["objectId"]
    except sync_api.Error as error:
        if STALE_NODE not in str(error):
            raise
        return f"yes (resolveNode refused: {STALE_NODE})"
    connected = cdp.send("Runtime.callFunctionOn", {
        "objectId": handle, "returnByValue": True,
        "functionDeclaration": "function () { return this.isConnected; }"})
    return "no (resolves, connected)" if connected["result"]["value"] else "no (resolves to detached node)"


# Chromium's DOM.resolveNode refusal for a backend node id it no longer holds.
STALE_NODE = "No node with given id"


class FailingCdp:
    """A CDP session whose `method` call fails with `message`; every other call answers `answers[method]`."""

    def __init__(self, method, message, answers):
        self.method, self.message, self.answers = method, message, answers

    def send(self, method, params=None):
        if method == self.method:
            raise sync_api.Error(self.message)
        return self.answers[method]


RESOLVED = {"DOM.resolveNode": {"object": {"objectId": "1"}},
            "Runtime.callFunctionOn": {"result": {"value": False}}}


@pytest.mark.parametrize("method, message", [
    ("DOM.resolveNode", "Target page, context or browser has been closed"),
    ("Runtime.callFunctionOn", "Protocol error (Runtime.callFunctionOn): Cannot find context with specified id"),
])
def test_stale_node_verdict_raises_unexpected_cdp_errors(method, message):
    # Only DOM.resolveNode's "No node with given id" refusal is data; any other CDP error is a harness error.
    with pytest.raises(sync_api.Error, match=re.escape(message)):
        stale_node_verdict(FailingCdp(method, message, RESOLVED), 7)


def test_stale_node_verdict_records_the_stale_node_refusal():
    cdp = FailingCdp("DOM.resolveNode", "Protocol error (DOM.resolveNode): No node with given id found", RESOLVED)
    assert stale_node_verdict(cdp, 7).startswith("yes (resolveNode refused")
