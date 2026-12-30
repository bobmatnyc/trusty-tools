"""page_replace_text over MCP on a page in a real Chromium (#14053, acceptance criterion 5).

Why: test_replace_text.py injects the shipped operation into a page itself, so it shows nothing of the broker,
the native host, the grant or the reply an agent gets.
What: each test opens fixtures/rich_text.html from a loopback server, takes the editor's ref from page_read and
calls the tool through [`Stack`] (stack.py lists what is real and what is fake). It checks the MCP reply and the
page: the editor's markup, and the edit events the page saw. A replacement is one beforeinput, which the
extension sends, and one input, which Chromium sends; one undo takes it back. A refusal has no event at all.
Opt-in: skipped, also in CI, unless TRUSTY_BROWSER_LIVE_BIN_DIR is set; then it fails, never skips, when a
prerequisite is missing. Run on macOS, from the repository root:
  cargo build -p trusty-browser --bins --features test-seams
  TRUSTY_BROWSER_LIVE_BIN_DIR=<the build's output directory> \\
    python3 -m pytest -q crates/trusty-browser/tests/live/test_replace_text_live.py
Add -rP to print the hashes of the binaries that ran.
Watch the desktop during a run (an operator's step, not automated here). No Keychain or permission dialog should
appear; if one does, send pytest one interrupt and click nothing. `pgrep -x SecurityAgent` is not enough: that
process may already run for an earlier dialog. Compare window numbers before and during the run instead, for the
owners SecurityAgent, coreautha and UserNotificationCenter:
  osascript -l JavaScript -e 'ObjC.import("CoreGraphics");
    ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(1, 0)))
      .map(w => w.kCGWindowOwnerName + " " + w.kCGWindowNumber).join("\\n")'
Test: `test_a_replacement_in_a_link_keeps_its_href_and_the_formatting_around_it`,
`test_a_replacement_across_formatting_keeps_the_rest_of_it_and_the_link`,
`test_a_refused_range_leaves_the_page_unchanged`.
"""

from pathlib import Path

import pytest

from stack import LIVE_ONLY, Stack

pytestmark = LIVE_ONLY

FIXTURE = Path(__file__).resolve().parents[1] / "extension" / "fixtures" / "rich_text.html"
EDITOR = "Post body"
MIXED = "<p>Alpha plain <b>bold words</b> <i>italic words</i> omega.</p>"
LINKED = '<p>See <a href="https://example.test/docs">the project handbook</a> for details.</p>'
MARKUP = "() => document.getElementById('editor').innerHTML"
RECORD = """() => {
  globalThis.edits = [];
  for (const type of ["beforeinput", "input", "paste"])
    document.addEventListener(type, e => edits.push([type, e.inputType ?? null]), true);
}"""
ONE_EDIT = [["beforeinput", "insertText"], ["input", "insertText"]]


@pytest.fixture(scope="module")
def site():
    with Stack() as stack:
        yield stack, stack.serve({"/": FIXTURE.read_bytes()})


@pytest.fixture
def tab(site):
    stack, server = site
    opened = stack.open(server.origin + "/")
    try:
        opened.page.evaluate(RECORD)
        yield opened
    finally:
        opened.close()


def test_a_replacement_in_a_link_keeps_its_href_and_the_formatting_around_it(tab):
    before = tab.page.evaluate(MARKUP)
    assert before.count("project") == 1 and before.endswith(LINKED), before
    failed, reply = tab.call("page_replace_text", ref=tab.ref(EDITOR), find="project", replace="team")
    edited = LINKED.replace("project", "team")
    assert not failed, reply
    assert (reply["ok"], reply["tab"], reply["matches"]) == (True, tab.tab, 1)
    assert (reply["before"], reply["after"]) == (LINKED, edited)
    # The bold and italic block and the plain one are part of this markup, so they are compared too.
    assert tab.page.evaluate(MARKUP) == before.replace(LINKED, edited)
    assert tab.page.evaluate("() => edits") == ONE_EDIT
    tab.page.evaluate("() => document.execCommand('undo')")
    assert tab.page.evaluate(MARKUP) == before


def test_a_replacement_across_formatting_keeps_the_rest_of_it_and_the_link(tab):
    # Plain text, all of the bold run and half of the italic one. The new text takes the format at the start of
    # the range, and Chromium writes the space that now starts the italic run as a no-break space.
    before = tab.page.evaluate(MARKUP)
    assert before.count(MIXED) == 1 and before.endswith(LINKED), before
    failed, reply = tab.call("page_replace_text", ref=tab.ref(EDITOR), find="plain bold words italic",
                             replace="NEW TEXT")
    edited = "<p>Alpha NEW TEXT<i>&nbsp;words</i> omega.</p>"
    assert not failed, reply
    assert (reply["ok"], reply["tab"], reply["matches"]) == (True, tab.tab, 1)
    assert (reply["before"], reply["after"]) == (MIXED, edited)
    assert tab.page.evaluate(MARKUP) == before.replace(MIXED, edited)
    assert tab.page.evaluate("() => edits") == ONE_EDIT


@pytest.mark.parametrize("find, error, matches", [
    ("words", "AmbiguousText", 2),  # once in bold, once in italic
    ("walrus", "TextNotFound", 0),
    ("See the project handbook for", "LinkInRange", 1),  # starts before the link and holds all of it
])
def test_a_refused_range_leaves_the_page_unchanged(tab, find, error, matches):
    before = tab.page.evaluate(MARKUP)
    failed, reply = tab.call("page_replace_text", ref=tab.ref(EDITOR), find=find, replace="X")
    assert failed, reply
    assert reply == {"ok": False, "error": error, "tab": tab.tab, "matches": matches}
    assert tab.page.evaluate(MARKUP) == before
    assert tab.page.evaluate("() => edits") == []
