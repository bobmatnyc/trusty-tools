"""page_read on non-semantic clickables and hidden or covered elements, in headless Chromium (#11359).

Why: failure modes F6 (a `div onclick` or `cursor:pointer` card is never listed) and F7 (a hidden or
covered element reads as visible) only show against a real layout, which the mocked-chrome tests lack.
What: loads fixtures/clickables.html from disk, injects the shipped extension/pages_read.js, and checks
each case's entry from `TrustyPageRead.pageRead` and `pageFind`. Every element's text is its name.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_read_clickables.py
Test: `test_read_lists_non_semantic_clickables_with_a_hint`, `test_read_adds_no_entry_or_hint_for_controls`,
`test_read_reports_hidden_state`, `test_read_reports_covered_from_the_centre_hit_test`,
`test_find_reports_the_same_state`.
"""

from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

HERE = Path(__file__).resolve().parent
SCRIPT = HERE.parents[1] / "extension" / "pages_read.js"
FIXTURE = HERE / "fixtures" / "clickables.html"
STATE = ("hint", "hidden", "covered")


@pytest.fixture(scope="module")
def tab():
    with sync_api.sync_playwright() as driver:
        browser = driver.chromium.launch(args=with_keychain())
        try:
            page = browser.new_page(viewport={"width": 1280, "height": 720})
            page.goto(FIXTURE.as_uri())
            page.add_script_tag(path=str(SCRIPT))
            yield page
        finally:
            browser.close()


@pytest.fixture(scope="module")
def entries(tab):
    result = tab.evaluate("() => TrustyPageRead.pageRead(512, {})")
    assert result["truncated"] is False
    return {e["name"]: e for e in result["elements"]}


def state(entry):
    return {k: entry[k] for k in STATE if k in entry}


@pytest.mark.parametrize("name", ["Onclick div", "Tab stop div", "Pointer card card detail", "Pointer span"])
def test_read_lists_non_semantic_clickables_with_a_hint(entries, name):
    assert name in entries, sorted(entries)
    assert state(entries[name]) == {"hint": "clickable"}


def test_read_adds_no_entry_or_hint_for_controls(entries):
    for name in ["Plain button", "Plain link", "Nested pointer", "Escaped button", "Aria shown button",
                 "Uncovered button", "Shadow button"]:
        assert state(entries[name]) == {}, name
    # A plain div, a tabindex=-1 div, an inherited cursor, a visibility:hidden onclick and a pointer span
    # inside a button are not reported on their own.
    for name in ["Plain div", "Negative tab div", "card detail", "Invisible onclick"]:
        assert name not in entries, name
    assert sum(name == "Nested pointer" for name in entries) == 1


@pytest.mark.parametrize("name, reason", [
    ("Aria hidden button", "aria-hidden"),
    ("Inert button", "inert"),
    ("Faded button", "opacity"),
    ("Clipped button", "clipped"),
    ("Overflow button", "clipped"),
])
def test_read_reports_hidden_state(entries, name, reason):
    assert entries[name].get("hidden") == reason, entries[name]


def test_read_reports_covered_from_the_centre_hit_test(entries):
    assert entries["Covered button"].get("covered") is True
    # A centre outside the viewport cannot be hit-tested, so it reports nothing.
    assert "covered" not in entries["Far button"]


def test_find_reports_the_same_state(tab):
    found = tab.evaluate("() => TrustyPageRead.pageFind({name: 'button', limit: 50})")
    by_name = {m["name"]: m for m in found["matches"]}
    assert by_name["Covered button"].get("covered") is True
    assert by_name["Inert button"].get("hidden") == "inert"
