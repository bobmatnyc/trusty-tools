"""page_type into date, time, datetime-local, month, week, color and range inputs, in headless Chromium (#14340).

Why: these fields sanitize every partial value to "", so key emulation never set them; whether a value is
accepted, normalized, refused or reverted depends on the real input element, React and the event loop.
What: serves fixtures/native_values.html (React 18.3.1 from fixtures/vendor) over http on 127.0.0.1, injects
the shipped extension/pages_read.js and pages.js, and drives pageType on each field. window.events logs every
focus, key, input and change event, so a refusal is shown to fire nothing.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_native_values.py
Test: `test_each_value_type_is_set`, `test_normalized_values_are_accepted`,
`test_the_step_base_comes_from_the_value_attribute`, `test_each_cause_refuses_with_no_event`,
`test_disabled_fieldset_and_readonly_refuse_with_no_event`, `test_a_value_already_held_fires_nothing`,
`test_an_empty_text_clears_a_date_field`, `test_a_react_date_field_keeps_the_value`,
`test_a_revert_is_reported`, `test_a_removed_field_answers_value_unconfirmed`,
`test_a_secret_value_field_never_echoes_its_value`.
"""

import functools
import http.server
import json
import threading
from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

HERE = Path(__file__).resolve().parent
EXTENSION = HERE.parents[1] / "extension"
FIXTURES = HERE / "fixtures"
FIELD = "label => document.querySelector(\"[aria-label=\" + JSON.stringify(label) + \"]\")"
VALUE = "label => (" + FIELD + ")(label).value"
# Takes the events logged so far and empties the log.
EVENTS = "() => window.events.splice(0)"


@pytest.fixture(scope="module")
def server():
    handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=str(FIXTURES))
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    httpd.RequestHandlerClass.log_message = lambda *args: None
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    try:
        yield httpd.server_address[1]
    finally:
        httpd.shutdown()


@pytest.fixture(scope="module")
def browser():
    with sync_api.sync_playwright() as driver:
        chromium = driver.chromium.launch(args=with_keychain())
        try:
            yield chromium
        finally:
            chromium.close()


@pytest.fixture()
def tab(browser, server):
    page = browser.new_page(viewport={"width": 1280, "height": 1600})
    try:
        page.goto(f"http://127.0.0.1:{server}/native_values.html", wait_until="load")
        page.wait_for_selector("[aria-label=react-date]")
        page.add_script_tag(path=str(EXTENSION / "pages_read.js"))
        page.add_script_tag(path=str(EXTENSION / "pages.js"))
        yield page
    finally:
        page.close()


def type_into(tab, name, text):
    """Read the page, empty the event log, then page_type `text` into the field named `name`."""
    entries = {e["name"]: e for e in tab.evaluate("() => TrustyPageRead.pageRead(512, {})")["elements"]}
    assert name in entries, sorted(entries)
    tab.evaluate(EVENTS)
    return tab.evaluate("([r, t]) => TrustyPages.pageType(r, t)", [entries[name]["ref"], text])


def done(value):
    return {"ok": True, "native": True, "value": value}


# Criterion 1: each type takes its HTML value format, with focus, input then change.
@pytest.mark.parametrize("name,text", [
    ("date", "2026-03-15"), ("time", "14:30"), ("datetime", "2026-03-15T10:30"), ("month", "2026-03"),
    ("week", "2026-W11"), ("color", "#00ff80"), ("range", "6"),
])
def test_each_value_type_is_set(tab, name, text):
    assert type_into(tab, name, text) == done(text)
    assert tab.evaluate(VALUE, name) == text
    assert tab.evaluate(EVENTS) == [f"{name}:focus", f"{name}:input", f"{name}:change"]


# A value the field normalizes is accepted, and the reply names the normalized form.
@pytest.mark.parametrize("name,text,held", [
    ("datetime", "2026-03-15T10:30:00", "2026-03-15T10:30"),
    ("datetime", "2026-03-15 10:30", "2026-03-15T10:30"),
    ("datetime-sec", "2026-03-15T10:30:45", "2026-03-15T10:30:45"),
    ("color", "#FF0000", "#ff0000"),
])
def test_normalized_values_are_accepted(tab, name, text, held):
    assert type_into(tab, name, text) == done(held)
    assert tab.evaluate(VALUE, name) == held


# The field has step 7 and no min, so its value attribute (a Monday) is the step base; the epoch was a Thursday.
def test_the_step_base_comes_from_the_value_attribute(tab):
    assert type_into(tab, "weekly", "2026-03-09") == done("2026-03-09")
    assert type_into(tab, "weekly", "2026-03-12") == {"error": "InvalidValue", "cause": "step_mismatch"}
    assert tab.evaluate(VALUE, "weekly") == "2026-03-09"


# Criterion 4: the field keeps its earlier value and sees no event, not even focus.
@pytest.mark.parametrize("name,text,cause", [
    ("bounded", "2025-12-31", "below_min"), ("bounded", "2027-01-01", "above_max"),
    ("bounded", "2026-02-30", "malformed"), ("bounded", "tomorrow", "malformed"),
    ("weekly", "2026-03-10", "step_mismatch"),
    # Seconds need a step attribute: the default step is 60 seconds.
    ("datetime", "2026-03-15T10:30:45", "step_mismatch"),
    ("range", "-2", "below_min"), ("range", "12", "above_max"), ("range", "3", "step_mismatch"),
    ("range", "abc", "malformed"), ("range", "1e999", "malformed"), ("range", "", "malformed"),
    ("color", "red", "malformed"), ("color", "#ff00", "malformed"), ("color", "", "malformed"),
])
def test_each_cause_refuses_with_no_event(tab, name, text, cause):
    before = tab.evaluate(VALUE, name)
    assert type_into(tab, name, text) == {"error": "InvalidValue", "cause": cause}
    assert tab.evaluate(VALUE, name) == before
    assert tab.evaluate(EVENTS) == []


# Criterion 3, and the text field in the disabled fieldset, which typed before #14340.
@pytest.mark.parametrize("name,text", [
    ("disabled-date", "2026-03-15"), ("fieldset-date", "2026-03-15"), ("fieldset-text", "typed"),
    ("readonly-date", "2026-03-15"), ("readonly-color", "#ff0000"), ("readonly-range", "20"),
])
def test_disabled_fieldset_and_readonly_refuse_with_no_event(tab, name, text):
    before = tab.evaluate(VALUE, name)
    assert type_into(tab, name, text) == {"error": "NotEditable"}
    assert tab.evaluate(VALUE, name) == before
    assert tab.evaluate(EVENTS) == []


def test_a_value_already_held_fires_nothing(tab):
    assert type_into(tab, "date", "2026-01-01") == done("2026-01-01")
    assert tab.evaluate(EVENTS) == []


def test_an_empty_text_clears_a_date_field(tab):
    assert type_into(tab, "date", "") == done("")
    assert tab.evaluate(VALUE, "date") == ""
    assert tab.evaluate(EVENTS) == ["date:focus", "date:input", "date:change"]


# Criterion 2: React saw the change, so a re-render keeps the date and Apply reads it.
def test_a_react_date_field_keeps_the_value(tab):
    assert type_into(tab, "react-date", "2026-03-15") == done("2026-03-15")
    tab.click("[aria-label=Rerender]")
    tab.wait_for_selector("text=Rerender 1")
    assert tab.evaluate(VALUE, "react-date") == "2026-03-15"
    tab.click("[aria-label=Apply]")
    assert tab.inner_text("#applied") == "2026-03-15"


# Criterion 5: a handler that reverts the value at once, or in a microtask, is seen in the reply.
@pytest.mark.parametrize("name", ["sync-revert", "micro-revert"])
def test_a_revert_is_reported(tab, name):
    assert type_into(tab, name, "2026-03-15") == done("2026-01-01")
    assert tab.evaluate(VALUE, name) == "2026-01-01"


def test_a_removed_field_answers_value_unconfirmed(tab):
    assert type_into(tab, "removed", "2026-03-15") == {"error": "ValueUnconfirmed"}


# #12246: a secret field (an autocomplete token) is set, but its value never comes back.
def test_a_secret_value_field_never_echoes_its_value(tab):
    for _ in range(2):  # the second call finds the value already held
        reply = type_into(tab, "otp-date", "2026-03-15")
        assert reply == {"ok": True, "native": True, "secret": True}
        assert "2026-03-15" not in json.dumps(reply)
    assert tab.evaluate(VALUE, "otp-date") == "2026-03-15"
