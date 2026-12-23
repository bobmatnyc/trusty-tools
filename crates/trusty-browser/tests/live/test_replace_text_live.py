"""page_replace_text over MCP on a page in a real Chromium (#14053, acceptance criterion 5).

Why: test_replace_text.py injects the shipped operation into a page itself, so it shows nothing of the broker,
the native host, the grant or the reply an agent gets.
What: each test opens fixtures/rich_text.html from a loopback server, takes the editor's ref from page_read and
calls the tool through [`Stack`] (stack.py lists what is real and what is fake). It checks the MCP reply and the
page: the editor's markup, and the edit events the page saw. The replacement's events show that the empty event
list of a refusal can fail.
Not in CI, and it fails, never skips, when a prerequisite is missing. Run on macOS, from the repository root:
  cargo build -p trusty-browser --bins --features test-seams
  TRUSTY_BROWSER_LIVE_BIN_DIR=<the build's output directory> \\
    python3 -m pytest -q crates/trusty-browser/tests/live/test_replace_text_live.py
Test: `test_a_replacement_in_a_link_keeps_its_href_and_the_formatting_around_it`,
`test_a_refused_range_leaves_the_page_unchanged`.
"""

from pathlib import Path

import pytest

from stack import Stack

FIXTURE = Path(__file__).resolve().parents[1] / "extension" / "fixtures" / "rich_text.html"
EDITOR = "Post body"
LINKED = '<p>See <a href="https://example.test/docs">the project handbook</a> for details.</p>'
MARKUP = "() => document.getElementById('editor').innerHTML"
RECORD = """() => {
  globalThis.edits = [];
  for (const type of ["beforeinput", "input", "paste"])
    document.addEventListener(type, () => edits.push(type), true);
}"""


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
    assert "input" in tab.page.evaluate("() => edits")


@pytest.mark.parametrize("find, error, matches", [
    ("words", "AmbiguousText", 2),  # once in bold, once in italic
    ("See the project handbook for", "LinkInRange", 1),  # starts before the link and holds all of it
])
def test_a_refused_range_leaves_the_page_unchanged(tab, find, error, matches):
    before = tab.page.evaluate(MARKUP)
    failed, reply = tab.call("page_replace_text", ref=tab.ref(EDITOR), find=find, replace="X")
    assert failed, reply
    assert reply == {"ok": False, "error": error, "tab": tab.tab, "matches": matches}
    assert tab.page.evaluate(MARKUP) == before
    assert tab.page.evaluate("() => edits") == []
