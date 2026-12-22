"""Replacing a text range inside a rich-text editor, in headless Chromium.

Why: no page operation can name a range inside an editor. Shift+arrow presses can select one, but the
replacement then goes in one character at a time, which splits a link while every call answers ok.
What: loads fixtures/rich_text.html, a plain contenteditable, injects the shipped extension/pages_read.js
and pages.js, takes the editor's ref from page_read and replaces a range by its text. Each test checks the
edited block's text, marks and `href`, and that every other block's markup is unchanged. `replace_text` is
the only place that names the operation, its arguments and its result.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_replace_text.py
Test: `test_replace_across_bold_and_italic`, `test_replace_link_middle_word_keeps_href`,
`test_replace_whole_link_text_keeps_href`, `test_replace_link_suffix_keeps_href`.
"""

from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

HERE = Path(__file__).resolve().parent
EXTENSION = HERE.parents[1] / "extension"
FIXTURE = HERE / "fixtures" / "rich_text.html"
MIXED, LINKED = 1, 2  # block positions in the fixture
LINK = "a[https://example.test/docs]"

# Each block's markup, and its text as [text, enclosing tags] runs. Text in two separate links stays two
# runs, so a split link shows.
BLOCKS = """() => [...document.getElementById("editor").children].map(block => {
  const runs = [], walk = document.createTreeWalker(block, NodeFilter.SHOW_TEXT);
  let last = null;
  for (let node; (node = walk.nextNode());) {
    if (!node.data) continue;
    const marks = [], link = node.parentElement.closest("a");
    for (let el = node.parentElement; el !== block; el = el.parentElement)
      marks.unshift(el.localName === "a" ? `a[${el.getAttribute("href")}]` : el.localName);
    if (last && last.link === link && last.run[1].join() === marks.join()) last.run[0] += node.data;
    else runs.push((last = {link, run:[node.data, marks]}).run);
  }
  return {html:block.outerHTML, runs};
})"""


@pytest.fixture(scope="module")
def browser():
    with sync_api.sync_playwright() as driver:
        launched = driver.chromium.launch(args=with_keychain())
        try:
            yield launched
        finally:
            launched.close()


@pytest.fixture
def tab(browser):
    page = browser.new_page(viewport={"width": 1280, "height": 720})
    try:
        page.goto(FIXTURE.as_uri())
        for script in ("pages_read.js", "pages.js"):
            page.add_script_tag(path=str(EXTENSION / script))
        yield page
    finally:
        page.close()


def replace_text(tab, ref, find, replace):
    """Replace the only occurrence of `find` inside the element `ref`; the one place that calls the operation."""
    result = tab.evaluate("([ref, find, replace]) => TrustyPages.pageReplaceText(ref, find, replace)",
                          [ref, find, replace])
    assert result.get("ok") is True, result


def replaced(tab, block, find, replace):
    """Replace `find` in the editor, check that only `block` changed, and return that block's runs."""
    read = tab.evaluate("() => TrustyPageRead.pageRead(512, {})")
    [editor] = [e for e in read["elements"] if e["name"] == "Post body"]
    before = tab.evaluate(BLOCKS)
    holding = [i for i, b in enumerate(before) if find in "".join(text for text, _ in b["runs"])]
    assert (len(before), holding) == (3, [block]), before
    replace_text(tab, editor["ref"], find, replace)
    after = tab.evaluate(BLOCKS)
    assert len(after) == len(before), after
    for i, (old, new) in enumerate(zip(before, after)):
        if i != block:
            assert new["html"] == old["html"]
    return after[block]["runs"]


def test_replace_across_bold_and_italic(tab):
    # Chrome's native result for this selection: the replacement takes the format at the start of the range
    # (plain here), the bold run goes, and the rest of the italic run keeps its mark. Chrome writes the space
    # that now starts the italic run as U+00A0.
    assert replaced(tab, MIXED, "plain bold words italic", "NEW TEXT") == [
        ["Alpha NEW TEXT", []], ["\N{NO-BREAK SPACE}words", ["i"]], [" omega.", []]]


def test_replace_link_middle_word_keeps_href(tab):
    assert replaced(tab, LINKED, "project", "team") == [
        ["See ", []], ["the team handbook", [LINK]], [" for details.", []]]


def test_replace_whole_link_text_keeps_href(tab):
    assert replaced(tab, LINKED, "the project handbook", "docs") == [
        ["See ", []], ["docs", [LINK]], [" for details.", []]]


def test_replace_link_suffix_keeps_href(tab):
    assert replaced(tab, LINKED, "handbook", "wiki") == [
        ["See ", []], ["the project wiki", [LINK]], [" for details.", []]]
