"""Replacing a text range inside a rich-text editor, in headless Chromium.

Why: no page operation can name a range inside an editor. Shift+arrow presses can select one, but the
replacement then goes in one character at a time, which splits a link while every call answers ok.
What: loads fixtures/rich_text.html, a plain contenteditable, injects the shipped extension/pages_read.js
and pages.js, takes the editor's ref from page_read and replaces a range by its text. Each test checks the
edited block's text, marks and `href`, and that every other block's markup is unchanged. `replace_text` is
the only place that names the operation, its arguments and its result.
The later tests (#14053) use fixtures/rich_text_editors.html, whose editors damage, cancel or hide content,
and check that such an edit is never reported ok.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_replace_text.py
Test: `test_replace_across_bold_and_italic`, `test_replace_from_inside_bold_into_italic`,
`test_replace_link_middle_word_keeps_href`,
`test_replace_whole_link_text_keeps_href`, `test_replace_link_suffix_keeps_href`,
`test_a_plain_word_changes_and_other_blocks_do_not`, `test_ambiguous_or_missing_text_is_refused_unchanged`,
`test_occurrence_chooses_a_match`, `test_damage_is_an_error_naming_the_content_now`,
`test_an_editor_that_cancels_or_applies_the_input`, `test_replace_inside_an_iframe`,
`test_stale_non_editable_and_secret_refs_are_refused`, `test_the_edit_is_one_input_and_keeps_a_marked_link`,
`test_a_range_that_would_remove_a_link_is_refused_unchanged`, `test_an_empty_replacement_deletes_a_link_in_its_range`,
`test_a_link_edge_survives_an_editor_that_keeps_links_on_paste_only`, `test_an_editor_that_pastes_plain_text_is_reported`,
`test_a_changed_card_and_a_late_change_are_seen`,
`test_an_icon_or_image_at_the_edit_is_refused_unchanged`, `test_an_icon_or_image_away_from_the_edit_does_not_block_it`,
`test_a_lost_icon_or_a_link_split_at_an_image_is_reported`,
`test_a_replacement_with_a_space_keeps_its_mark_or_link`, `test_markup_shows_nothing_page_read_withholds`,
`test_an_empty_replacement_deletes_the_range`.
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
    tab.add_script_tag(path=str(EXTENSION / "pages_text.js"))
    result = tab.evaluate("([ref, find, replace]) => TrustyPageText.pageReplaceText(ref, find, replace)",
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


def test_replace_from_inside_bold_into_italic(tab):
    # #14053: the range starts inside the bold run, so the new text is bold; the rest of each run keeps its mark.
    assert replaced(tab, MIXED, "words italic", "NEW TEXT") == [
        ["Alpha plain ", []], ["bold NEW TEXT", ["b"]], [" words", ["i"]], [" omega.", []]]


def test_replace_link_middle_word_keeps_href(tab):
    assert replaced(tab, LINKED, "project", "team") == [
        ["See ", []], ["the team handbook", [LINK]], [" for details.", []]]


def test_replace_whole_link_text_keeps_href(tab):
    assert replaced(tab, LINKED, "the project handbook", "docs") == [
        ["See ", []], ["docs", [LINK]], [" for details.", []]]


def test_replace_link_suffix_keeps_href(tab):
    assert replaced(tab, LINKED, "handbook", "wiki") == [
        ["See ", []], ["the project wiki", [LINK]], [" for details.", []]]


# #14053: the refusals and the damage report, on the synthetic editors.
EDITORS = HERE / "fixtures" / "rich_text_editors.html"
WORD = 0  # block position in rich_text.html


@pytest.fixture
def editors(tab):
    tab.goto(EDITORS.as_uri())
    tab.wait_for_function("frames[0].document.querySelector('[contenteditable]')")
    for script in ("pages_read.js", "pages.js", "pages_text.js"):
        tab.add_script_tag(path=str(EXTENSION / script))
    return tab


def ask(tab, name, find, replace, occurrence=None):
    """The operation's raw reply for the element `name`."""
    if not tab.evaluate("() => !!globalThis.TrustyPageText"):
        tab.add_script_tag(path=str(EXTENSION / "pages_text.js"))
    read = tab.evaluate("() => TrustyPageRead.pageRead(512, {})")
    [el] = [e for e in read["elements"] if e["name"] == name]
    return tab.evaluate("args => TrustyPageText.pageReplaceText(...args)", [el["ref"], find, replace, occurrence])


def html(tab, name):
    return tab.evaluate("name => document.querySelector(`[aria-label=\"${name}\"]`).innerHTML", name)


def test_a_plain_word_changes_and_other_blocks_do_not(tab):
    assert replaced(tab, WORD, "brown", "red") == [["The quick red fox jumps over the lazy dog.", []]]


@pytest.mark.parametrize("find, occurrence, refusal", [
    ("words", None, {"error": "AmbiguousText", "matches": 2}),
    ("walrus", None, {"error": "TextNotFound", "matches": 0}),
    ("words", 3, {"error": "TextNotFound", "matches": 2}),
    # Text of two blocks is not one range.
    ("dog.Alpha", None, {"error": "TextNotFound", "matches": 0}),
])
def test_ambiguous_or_missing_text_is_refused_unchanged(tab, find, occurrence, refusal):
    before = html(tab, "Post body")
    assert ask(tab, "Post body", find, "X", occurrence) == refusal
    assert html(tab, "Post body") == before


def test_occurrence_chooses_a_match(tab):
    before = tab.evaluate(BLOCKS)
    reply = ask(tab, "Post body", "words", "letters", 2)
    assert reply == {"ok": True, "view": {
        "matches": 2, "before": "<p>Alpha plain <b>bold words</b> <i>italic words</i> omega.</p>",
        "after": "<p>Alpha plain <b>bold words</b> <i>italic letters</i> omega.</p>"}}
    after = tab.evaluate(BLOCKS)
    assert after[MIXED]["runs"][3] == ["italic letters", ["i"]]
    assert [after[WORD], after[LINKED]] == [before[WORD], before[LINKED]]


@pytest.mark.parametrize("name, find, replace, cause, before, after", [
    ("Drops links", "guide", "manual", "A link was lost, split or changed",
     '<p>Read <a href="https://example.test/a">the guide</a> first.</p>', "<p>Read the manual first.</p>"),
    # The text asked for is right; the block after it is not.
    ("Edits elsewhere", "word", "line", "The formatting changed",
     "<p>One word here.</p><p>Neighbour <b>text</b>.</p>", "<p>One line here.</p><p>Neighbour text.</p>"),
    ("Drops marks late", "word", "text", "The formatting changed",
     "<p>One <b>bold word</b> here.</p>", "<p>One bold text here.</p>"),
])
def test_damage_is_an_error_naming_the_content_now(editors, name, find, replace, cause, before, after):
    reply = ask(editors, name, find, replace)
    assert reply == {"error": "TextDamaged", "cause": cause, "matches": 1, "before": before, "after": after}
    assert html(editors, name).startswith(after)  # What it reports is what the page holds; nothing was undone.


def test_an_editor_that_cancels_or_applies_the_input(editors):
    assert ask(editors, "Cancels", "this", "that") == {"error": "TextDropped", "typed": 4, "accepted": 0, "entered": ""}
    assert html(editors, "Cancels") == "<p>Keep this text.</p>"
    assert ask(editors, "Applies itself", "this", "that")["ok"] is True
    assert html(editors, "Applies itself") == "<p>Keep that text.</p>"
    # An editor that left the document cannot be compared, so the outcome is unknown.
    assert ask(editors, "Replaces itself", "this", "that") == {"error": "EditorReplaced"}


def test_replace_inside_an_iframe(editors):
    reply = ask(editors, "Framed", "framed page", "inner page")
    after = '<p>Go to <a href="https://example.test/f">the inner page</a> now.</p>'
    assert reply == {"ok": True, "view": {"matches": 1, "after": after,
                                          "before": after.replace("inner", "framed")}}
    assert editors.frames[1].evaluate("document.querySelector('[contenteditable]').innerHTML") == after + "<p>Other.</p>"


def test_stale_non_editable_and_secret_refs_are_refused(editors):
    gone = editors.evaluate("() => TrustyPageText.pageReplaceText('1.999', 'a', 'b')")
    assert gone == {"error": "StaleElement"}
    assert ask(editors, "Plain field", "this", "that") == {"error": "NotEditable"}
    assert ask(editors, "Sheds focus", "this", "that") == {"error": "NotTypable"}
    # A match, a miss and a count would each tell what the field holds, so all answer the same.
    for find in ("135791", "1", "absent"):
        assert ask(editors, "Secret", find, "x") == {"error": "NotTypable"}
    assert html(editors, "Secret") == "135791"
    # A secret field inside an editor is no part of its text.
    assert ask(editors, "Withholds", "246810", "x") == {"error": "TextNotFound", "matches": 0}


def test_the_edit_is_one_input_and_keeps_a_marked_link(editors):
    # Chrome's own insertText drops the link for both: a whole link with a mark inside, and a range that starts
    # in the link and ends after it.
    link = '<a href="https://example.test/b">'
    start = html(editors, "Counts edits")
    assert ask(editors, "Counts edits", "bold link", "docs page")["ok"] is True
    assert html(editors, "Counts edits") == f"<p>Start {link}<b>docs page</b></a> tail words.</p>"
    editors.evaluate("() => document.execCommand('undo')")
    assert html(editors, "Counts edits") == start
    assert editors.evaluate("() => edits.map(e => e[0])") == ["beforeinput", "input", "input"]  # The last is the undo.
    assert ask(editors, "Counts edits", "link tail", "site end")["ok"] is True
    assert html(editors, "Counts edits") == f"<p>Start {link}<b>bold</b> site end</a> words.</p>"
    assert ask(editors, "Counts edits", "words", "text")["ok"] is True
    assert editors.evaluate("() => edits.map(e => e.slice(0, 2))")[3:] == [
        ["beforeinput", "insertFromPaste"], ["input", ""], ["beforeinput", "insertText"], ["input", "insertText"]]


@pytest.mark.parametrize("find, replace", [
    ("the docs page", "the guide page"), ("docs page", None), ("the docs", "x"),
    # Starts in one link and holds all of the next.
    ("onesecond", "x"),
])
def test_a_range_that_would_remove_a_link_is_refused_unchanged(editors, find, replace):
    before = html(editors, "Links")
    if replace is None:  # The text goes into the link it starts in, so that link stays.
        assert ask(editors, "Links", find, "guide")["ok"] is True
        assert '<a href="https://example.test/docs">guide</a> now.' in html(editors, "Links")
        return
    assert ask(editors, "Links", find, replace) == {"error": "LinkInRange", "matches": 1}
    assert html(editors, "Links") == before


def test_an_empty_replacement_deletes_a_link_in_its_range(editors):
    assert ask(editors, "Links", "the docs page ", "")["ok"] is True
    assert html(editors, "Links").startswith("<p>See now.</p>")
    # A link with no text is not named by the text around it, so it is not replaced with it.
    assert ask(editors, "Links", "Gap here", "x") == {"error": "LinkInRange", "matches": 1}


@pytest.mark.parametrize("find, replace, text", [
    ("the project handbook", "docs", "docs"), ("handbook", "wiki", "the project wiki"),
])
def test_a_link_edge_survives_an_editor_that_keeps_links_on_paste_only(editors, find, replace, text):
    assert ask(editors, "Keeps links on paste", find, replace)["ok"] is True
    after = f'<p>See <a href="https://example.test/docs">{text}</a> for details.</p>'
    assert html(editors, "Keeps links on paste") == after


PARTS = {"ICON": '<i class="icon"></i>', "IMAGE": '<img alt="">', "SVG": "<svg><path></path></svg>",
         "BUTTON": "<button>k</button>"}
ICON, IMAGE = PARTS["ICON"], PARTS["IMAGE"]


def filled(markup):
    for name, part in PARTS.items():
        markup = markup.replace(name, part)
    return markup


def holding(tab, markup, on_input=None):
    """Give the "Links" editor one paragraph, and run `on_input` in the page after each input."""
    tab.evaluate("""([markup, code]) => {
      const el = document.querySelector('[aria-label="Links"]');
      el.innerHTML = `<p>${markup}</p>`;
      if (code) el.addEventListener("input", new Function(code));
    }""", [markup, on_input])
    return f"<p>{markup}</p>"


# Each lost or split something with ok, or was damaged, when the link or mark was rebuilt.
@pytest.mark.parametrize("wrap", ['<a href="https://example.test/g">{}</a>', "<b>{}</b>", "<i>{}</i>"])
@pytest.mark.parametrize("markup, find, replace", [
    ("See [ICONthe guide] now.", "guide", "docs"), ("See [the<span id=\"bm\"></span> guide] now.", "guide", "docs"),
    ("See [the guideICON] now.", "the guide", ""), ("See ICON[the guide] now.", "guide", "docs"),
    ("See [the guide]ICON now.", "guide", "docs"), ("See [the ICONguide] now.", "the guide", "docs"),
    ("See [the guideIMAGE] now.", "guide", "docs"), ("See [IMAGEthe guide] now.", "guide", "docs"),
    ("See [the guide]ICON now.", "guide", ""), ("See SVG[the guide] now.", "guide", "docs"),
    ("See [the guide]SVG now.", "guide", "docs"), ("See [the guide]BUTTON now.", "guide", "docs"),
])
def test_an_icon_or_image_at_the_edit_is_refused_unchanged(editors, wrap, markup, find, replace):
    head, _, rest = markup.partition("[")
    inner, _, tail = rest.partition("]")
    before = holding(editors, filled(head + wrap.format(inner) + tail))
    assert ask(editors, "Links", find, replace) == {"error": "EmbeddedContent", "matches": 1}
    assert html(editors, "Links") == before


@pytest.mark.parametrize("wrap", ['<a href="https://example.test/g">{}</a>', "<b>{}</b>", "<i>{}</i>"])
@pytest.mark.parametrize("markup, find, replace", [
    ("SeeICON {} now.", "guide", "docs"), ("SICONee {} now, thenIMAGE.", "the guide", "docs"),
    ("See {} now ICONIMAGE", "guide", "docs"), ("SICONee {} now.", "now", "then"), ("See {} now, thenICON.", "the guide", ""),
    ("SeeSVG {} now.", "guide", "docs"), ("See {} now, thenBUTTON.", "guide", "docs"),
])
def test_an_icon_or_image_away_from_the_edit_does_not_block_it(editors, wrap, markup, find, replace):
    before = holding(editors, filled(markup).format(wrap.format("the guide")))
    assert ask(editors, "Links", find, replace)["ok"] is True
    gone = before.replace(wrap.format("the guide"), "") if not replace else before.replace(find, replace)
    assert html(editors, "Links").replace("&nbsp;", " ") == gone


def test_a_lost_icon_or_a_link_split_at_an_image_is_reported(editors):
    cause = "The blocks or embedded content changed"
    holding(editors, f"One word here.{ICON} End.", "document.querySelector('.icon')?.remove()")
    lost = ask(editors, "Links", "word", "line")
    assert (lost["error"], lost["cause"], lost["after"]) == ("TextDamaged", cause, "<p>One line here. End.</p>")
    holding(editors, f'One word, <a href="https://example.test/g">guide{IMAGE}</a>.', """
      const a = document.querySelector('[aria-label="Links"] a'), b = a.cloneNode(false);
      if (a.childNodes.length > 1) { b.append(a.lastChild); a.after(b); }""")
    split = ask(editors, "Links", "word", "line")
    assert (split["error"], split["cause"]) == ("TextDamaged", cause)


def test_an_editor_that_pastes_plain_text_is_reported(editors):
    reply = ask(editors, "Pastes plain text", "the project handbook", "the docs")
    assert (reply["error"], reply["cause"]) == ("TextDamaged", "A link was lost, split or changed")
    assert reply["after"] == "<p>See the docs&nbsp;for details.</p>"


def test_a_changed_card_and_a_late_change_are_seen(editors):
    card = ask(editors, "Changes its card", "word", "line")
    assert (card["error"], card["cause"]) == ("TextDamaged", "The blocks or embedded content changed")
    late = ask(editors, "Unwraps at 150", "guide", "manual")
    assert (late["error"], late["after"]) == ("TextDamaged", "<p>Read the manual first.</p>")
    # Cancelled, then applied by the editor itself: a done edit, never TextDropped.
    assert ask(editors, "Applies at 200", "this", "that")["ok"] is True


@pytest.mark.parametrize("find, block, runs", [
    # Chrome's own insertText puts text that holds a space outside a mark or a link's end.
    ("bold", MIXED, [["Alpha plain ", []], ["two words words", ["b"]], [" ", []], ["italic words", ["i"]], [" omega.", []]]),
    ("the project handbook", LINKED, [["See ", []], ["two words", [LINK]], [" for details.", []]]),
])
def test_a_replacement_with_a_space_keeps_its_mark_or_link(tab, find, block, runs):
    assert replaced(tab, block, find, "two words") == runs


def test_markup_shows_nothing_page_read_withholds(editors):
    reply = ask(editors, "Withholds", "Shown", "Seen")
    assert reply["view"] == {"matches": 1, "before": "<p>Shown word <span> end.</p>",
                             "after": "<p>Seen word <span> end.</p>"}


def test_an_empty_replacement_deletes_the_range(tab):
    assert replaced(tab, LINKED, "project ", "") == [
        ["See ", []], ["the handbook", [LINK]], [" for details.", []]]
