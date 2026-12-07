"""page_find reports shown containers by role and name, in headless Chromium (#12776).

Why: a dialog was only ever a match's `in`, so `page_find role=dialog` and `name=<dialog name>` answered [].
What: loads fixtures/dialogs.html, injects the shipped extension/pages_read.js, and calls
`TrustyPageRead.pageFind`. A container's role is its role attribute, else its kind; its name is its aria-label
or aria-labelledby, else its first heading, legend or caption; a row's own text is not its name.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_find_dialog.py
Test: `test_find_role_dialog_returns_the_shown_dialogs`, `test_find_name_returns_a_container`,
`test_find_matches_a_clickable_row_as_a_row`, `test_find_skips_dialogs_that_show_nothing`, `test_find_drops_a_dialog_once_it_closes`,
`test_find_without_role_or_name_reports_no_container`.
"""

from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

HERE = Path(__file__).resolve().parent
SCRIPT = HERE.parents[1] / "extension" / "pages_read.js"
FIXTURE = HERE / "fixtures" / "dialogs.html"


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
        page.add_script_tag(path=str(SCRIPT))
        yield page
    finally:
        page.close()


def find(tab, **options):
    return tab.evaluate("options => TrustyPageRead.pageFind(options)", options)


def test_find_role_dialog_returns_the_shown_dialogs(tab):
    found = find(tab, role="dialog")
    assert found["truncated"] is False
    by_name = {m["name"]: m for m in found["matches"]}
    names = [m["name"] for m in found["matches"]]
    # #12776 review: a focusable dialog (tabindex=0, also reported as clickable) is matched as a dialog, once.
    assert sorted(names) == ["Delete account", "Focus trap", "Session expiring", "Tab stop dialog",
                             "Untabbable dialog"], found
    dialog = by_name["Delete account"]
    assert (dialog["tag"], dialog["role"]) == ("dialog", "dialog")
    assert dialog["ref"] and "hint" not in dialog
    assert by_name["Session expiring"]["role"] == "alertdialog"
    for name, tag in [("Focus trap", "div"), ("Untabbable dialog", "dialog"), ("Tab stop dialog", "dialog")]:
        assert (by_name[name]["tag"], by_name[name]["role"]) == (tag, "dialog"), by_name[name]
        assert by_name[name]["ref"]
    # The reported ref scopes a later find to the dialog's own controls.
    inner = find(tab, within_ref=dialog["ref"], role="button")
    assert [m["name"] for m in inner["matches"]] == ["Confirm"]
    assert inner["matches"][0]["in"] == {"role": "dialog", "name": "Delete account", "ref": dialog["ref"]}


@pytest.mark.parametrize("name, role, tag", [
    ("delete ACCOUNT", "dialog", "dialog"),
    ("Session expiring", "alertdialog", "div"),
    ("Focus trap", "dialog", "div"),
    ("Untabbable dialog", "dialog", "dialog"),
    ("Tab stop dialog", "dialog", "dialog"),
    ("Site links", "navigation", "nav"),
    ("Order 42", "row", "tr"),
    # An unlabelled row's own text is not its name, so only the button inside it matches.
    ("Remove item", "button", "button"),
])
def test_find_name_returns_a_container(tab, name, role, tag):
    matches = find(tab, name=name)["matches"]
    assert [(m["role"], m["tag"]) for m in matches] == [(role, tag)], matches


def test_find_matches_a_clickable_row_as_a_row(tab):
    # #12776 review: an onclick row keeps its clickable hint but is a row, and its own text is not its name.
    rows = find(tab, role="row")["matches"]
    assert [(m["tag"], m["role"], m["name"]) for m in rows] == [("tr", "row", "Order 42"), ("tr", "row", ""),
                                                                ("tr", "row", "")], rows
    assert [m.get("hint") for m in rows] == [None, None, "clickable"], rows
    assert find(tab, name="Gadget clickable")["matches"] == []
    assert len(find(tab, text="Gadget clickable")["matches"]) == 1


@pytest.mark.parametrize("options", [{"name": "Closed dialog"}, {"name": "Hidden dialog"},
                                     {"role": "dialog", "name": "Closed"}, {"name": "Closed action"}])
def test_find_skips_dialogs_that_show_nothing(tab, options):
    found = find(tab, **options)
    assert (found["matches"], found["truncated"]) == ([], False), found


def test_find_drops_a_dialog_once_it_closes(tab):
    assert len(find(tab, role="dialog", name="Delete account")["matches"]) == 1
    tab.evaluate("() => document.getElementById('confirm').close()")
    assert find(tab, role="dialog", name="Delete account")["matches"] == []
    assert find(tab, name="Delete account")["matches"] == []


def test_find_without_role_or_name_reports_no_container(tab):
    found = find(tab, text="Are you sure")
    assert [(m["tag"], m["name"]) for m in found["matches"]] == [("button", "Confirm")]
    assert found["matches"][0]["in"]["role"] == "dialog"
