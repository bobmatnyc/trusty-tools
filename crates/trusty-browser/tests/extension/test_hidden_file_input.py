"""A file input the page does not show is listed for page_upload only, in headless Chromium (#14652).

Why: whether an element has a box, and what a hit test at a missing box answers, only a real layout shows; the
fake document of tests/js/hidden_file_input.test.mjs states both.
What: loads fixtures/hidden_file_input.html from disk, injects the shipped extension/pages_read.js and pages.js,
and reads, uploads to and acts on each file input. window.events logs what the page saw.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_hidden_file_input.py
Test: `test_read_and_find_list_each_hidden_file_input`, `test_no_other_hidden_element_is_listed`,
`test_viewport_only_leaves_out_a_file_input_that_is_not_shown`, `test_upload_sets_files_and_fires_input_and_change`,
`test_a_disabled_hidden_file_input_is_refused`, `test_no_other_action_works_on_a_hidden_file_input`,
`test_an_unlabelled_hidden_file_input_is_found_as_a_file`, `test_a_hidden_container_is_neither_returned_nor_matched`.
"""

import base64
from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

HERE = Path(__file__).resolve().parent
EXTENSION = HERE.parents[1] / "extension"
FIXTURE = HERE / "fixtures" / "hidden_file_input.html"
HIDDEN = {"File display": "display", "File visibility": "visibility", "File size": "size", "File parent": "display",
          "File disabled": "display", "File shadow": "display", "File frame": "display"}
FILES = [{"name": "a.txt", "type": "text/plain", "data": base64.b64encode(b"hi").decode()}]


@pytest.fixture(scope="module")
def browser():
    with sync_api.sync_playwright() as driver:
        chromium = driver.chromium.launch(args=with_keychain())
        try:
            yield chromium
        finally:
            chromium.close()


@pytest.fixture
def tab(browser):
    page = browser.new_page(viewport={"width": 1280, "height": 720})
    try:
        page.goto(FIXTURE.as_uri())
        for name in ("pages_read.js", "pages.js"):
            page.add_script_tag(path=str(EXTENSION / name))
        yield page
    finally:
        page.close()


def read(tab, **options):
    result = tab.evaluate("options => TrustyPageRead.pageRead(512, options)", options)
    return {e["name"]: e for e in result["elements"]}


def upload(tab, ref, files=FILES):
    return tab.evaluate("([ref, files]) => TrustyPages.pageSetFiles(ref, files)", [ref, files])


def test_read_and_find_list_each_hidden_file_input(tab):
    entries = read(tab)
    assert {name: e.get("hidden") for name, e in entries.items() if e.get("type") == "file"} == {
        **HIDDEN, "File shown": None}
    assert entries["File shadow"]["within"] == "shadow"
    assert entries["File frame"]["within"] == "iframe"
    found = tab.evaluate("() => TrustyPageRead.pageFind({role: 'textbox', limit: 50})")["matches"]
    assert {m["name"]: (m["ref"], m.get("hidden")) for m in found} == {
        name: (entries[name]["ref"], reason) for name, reason in {**HIDDEN, "File shown": None}.items()}


def test_no_other_hidden_element_is_listed(tab):
    assert set(read(tab)) == {"Upload", "File shown", *HIDDEN}


def test_viewport_only_leaves_out_a_file_input_that_is_not_shown(tab):
    assert set(read(tab, viewport_only=True)) == {"Upload", "File shown", "File size"}


@pytest.mark.parametrize("name", [n for n in HIDDEN if n != "File disabled"])
def test_upload_sets_files_and_fires_input_and_change(tab, name):
    entry = read(tab)[name]
    assert upload(tab, entry["ref"]) == {"ok": True}
    after = read(tab)[name]
    assert (after["files"], after["ref"]) == (["a.txt"], entry["ref"])
    # The top page logs nothing from the frame's document, nor a change event, which stays in its shadow root.
    seen = {"File frame": [], "File shadow": ["input"]}.get(name, ["input", "change"])
    assert tab.evaluate("() => window.events") == [name + " " + kind for kind in seen]


def test_a_disabled_hidden_file_input_is_refused(tab):
    entry = read(tab)["File disabled"]
    assert entry["disabled"] is True
    assert upload(tab, entry["ref"]) == {"error": "NotEditable"}
    assert tab.evaluate("() => window.events") == []


@pytest.mark.parametrize("name", list(HIDDEN))
def test_no_other_action_works_on_a_hidden_file_input(tab, name):
    entries = read(tab)
    got = tab.evaluate("""([ref, button]) => {
      const p = TrustyPages;
      return [p.pageTarget(ref), p.pageHover(ref), p.pagePress(ref, "Enter", []), p.pageDrag(ref, button),
        p.pageDrag(button, ref), p.pageType(ref, "x")].map(r => r.error);
    }""", [entries[name]["ref"], entries["Upload"]["ref"]])
    assert got == ["Obscured"] * 5 + ["NotEditable"]
    assert tab.evaluate("() => window.events") == []


@pytest.mark.parametrize("terms", [{"role": "file"}, {"name": "file"}, {"text": "file"}])
def test_an_unlabelled_hidden_file_input_is_found_as_a_file(tab, terms):
    tab.evaluate("""() => { document.body.innerHTML = "<input type=text>".repeat(12) +
      "<button>Upload</button><input type=file style='display:none'><input type=file>"; }""")
    found = tab.evaluate("terms => TrustyPageRead.pageFind(terms)", terms)
    assert [(m["type"], m.get("hidden")) for m in found["matches"]] == [("file", "display")]
    assert found["truncated"] is False


def test_a_hidden_container_is_neither_returned_nor_matched(tab):
    tab.evaluate("""() => { document.body.innerHTML = "<ul aria-label=Files><li>List words" +
      "<form style='display:none' aria-label='Hidden form'>Form words<input type=file></form></li></ul>"; }""")
    find = "terms => TrustyPageRead.pageFind(terms).matches.filter(m => m.tag === 'input').map(m => m.in?.name)"
    assert tab.evaluate(find, {"role": "file"}) == ["Files"]
    assert tab.evaluate(find, {"text": "Form words"}) == []
    assert tab.evaluate(find, {"text": "List words"}) == ["Files"]
