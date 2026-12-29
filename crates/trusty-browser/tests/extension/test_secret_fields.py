"""Secret-field typing, the focus checks and the read leak, in headless Chromium (#12246, #12437).

Why: whether a field is secret depends on the computed `type`, the `autocomplete` tokens, shadow roots and
frames, which only a real DOM shows; the mocked-chrome tests return canned results.
What: serves fixtures/secret_fields.html over http on 127.0.0.1 (the cross-origin child is `child.test`,
mapped to 127.0.0.1), injects the shipped extension/pages_read.js and pages.js, and checks that a read
omits every secret value, that typing and character presses into a secret field work with no grant
(#12437), and that pageFocus refuses a focus that does not hold the click point or sits on an unreadable
frame owner.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_secret_fields.py
Test: `test_read_omits_the_value_of_every_secret_field`, `test_read_omits_a_secret_value_in_a_child_frame`,
`test_typing_into_a_secret_field_needs_no_grant`, `test_a_tab_into_a_secret_field_keeps_typing`,
`test_a_character_press_into_a_secret_field_needs_no_grant`,
`test_a_cross_origin_child_secret_field_types_by_ref`,
`test_focus_check_accepts_the_focused_field`, `test_focus_inside_an_object_document_is_accepted`,
`test_focus_on_an_unreadable_frame_owner_refuses`, `test_a_press_on_an_unreadable_frame_owner_refuses`,
`test_focus_that_does_not_hold_the_click_point_refuses`,
`test_no_name_or_find_match_carries_secret_content`,
`test_include_text_redacts_secret_editing_hosts`, `test_a_secret_input_value_is_not_stripped_from_text`,
`test_the_two_classifier_copies_are_identical`,
`test_a_secret_field_carries_no_attributes` (#12777). No extension API is stubbed; the real-extension checks are in
test_secret_fields_live.py.
"""

import functools
import http.server
import re
import threading
from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

HERE = Path(__file__).resolve().parent
EXTENSION = HERE.parents[1] / "extension"
FIXTURES = HERE / "fixtures"
SECRET = ["pw", "pw-upper", "current", "new", "otp", "otp-area", "otp-edit", "flip", "shadow-pw", "frame-pw"]
PLAIN = {"user": "plain-user", "note": "plain-note", "plain-area": "plain-area-text",
         "frame-user": "plain-frame-user"}
FIND = """label => {
  const scan = doc => {
    const hit = doc.querySelector('[aria-label="' + label + '"]');
    if (hit) return hit;
    for (const el of doc.querySelectorAll("*")) {
      if (el.shadowRoot) { const h = scan(el.shadowRoot); if (h) return h; }
      if (el.localName === "iframe" || el.localName === "object") {
        let d = null;
        try { d = el.contentDocument; } catch { d = null; }
        if (d) { const h = scan(d); if (h) return h; }
      }
    }
    return null;
  };
  return scan(document);
}"""
VALUE = "(label) => { const el = (" + FIND + ")(label); return el.isContentEditable ? el.textContent : el.value; }"
FOCUS = "(label) => (" + FIND + ")(label).focus()"
# #12246: pageFocus also takes the click point: the centre of the named element (aria-label, else id),
# scrolled into view, in top-viewport CSS pixels.
POINT = """label => {
  const el = (""" + FIND + """)(label) || document.getElementById(label);
  el.scrollIntoView({block: "center", inline: "center"});
  const r = el.getBoundingClientRect();
  let x = r.left + r.width / 2, y = r.top + r.height / 2;
  for (let w = el.ownerDocument.defaultView; w.frameElement; w = w.parent) {
    const f = w.frameElement, b = f.getBoundingClientRect(), s = f.ownerDocument.defaultView.getComputedStyle(f);
    x += b.left + f.clientLeft + parseFloat(s.paddingLeft);
    y += b.top + f.clientTop + parseFloat(s.paddingTop);
  }
  return {x, y};
}"""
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
        chromium = driver.chromium.launch(args=with_keychain("--host-resolver-rules=MAP child.test 127.0.0.1"))
        try:
            yield chromium
        finally:
            chromium.close()


def load(frame):
    frame.add_script_tag(path=str(EXTENSION / "pages_read.js"))
    frame.add_script_tag(path=str(EXTENSION / "pages.js"))


@pytest.fixture()
def tab(browser, server):
    page = browser.new_page(viewport={"width": 1280, "height": 1200})
    try:
        page.goto(f"http://127.0.0.1:{server}/secret_fields.html", wait_until="load")
        load(page.main_frame)
        yield page
    finally:
        page.close()


def top_origin(server):
    return f"http://127.0.0.1:{server}"


def child(tab):
    frame = next(f for f in tab.frames
                 if f.url.startswith("http://child.test:") and f.url.endswith("/secret_child.html"))
    load(frame)
    return frame


def refs(frame):
    result = frame.evaluate("() => TrustyPageRead.pageRead(512, {})")
    return {e["name"]: e for e in result["elements"]}


def type_into(frame, ref, text):
    return frame.evaluate("([r, t]) => TrustyPages.pageType(r, t)", [ref, text])


def test_read_omits_the_value_of_every_secret_field(tab):
    entries = refs(tab.main_frame)
    for name in SECRET[:-1]:
        assert name in entries, sorted(entries)
        assert "value" not in entries[name], entries[name]
    for name, value in PLAIN.items():
        if name != "frame-user":
            assert entries[name]["value"] == value, entries[name]
    read = tab.main_frame.evaluate("() => JSON.stringify(TrustyPageRead.pageRead(512, {}))")
    assert "leak-" not in read


def test_read_omits_a_secret_value_in_a_child_frame(tab):
    entries = refs(child(tab))
    assert "value" not in entries["frame-pw"]
    assert entries["frame-user"]["value"] == "plain-frame-user"


# #12437: no grant exists; every secret field types like a plain one.
@pytest.mark.parametrize("name", SECRET[:-1])
def test_typing_into_a_secret_field_needs_no_grant(tab, name):
    ref = refs(tab.main_frame)[name]["ref"]
    assert type_into(tab, ref, "typed-secret") == {"ok": True}
    assert tab.evaluate(VALUE, name) == "typed-secret"


def test_plain_fields_type_without_a_grant(tab):
    ref = refs(tab.main_frame)["note"]["ref"]
    assert type_into(tab, ref, "hello") == {"ok": True}
    assert tab.evaluate(VALUE, "note") == "hello"


# #12437: a Tab into a secret field no longer stops the typing.
def test_a_tab_into_a_secret_field_keeps_typing(tab):
    ref = refs(tab.main_frame)["user"]["ref"]
    assert type_into(tab, ref, "ab\tsecret") == {"ok": True}
    assert tab.evaluate(VALUE, "user") == "ab"
    assert "secret" in tab.evaluate(VALUE, "pw")


def test_a_character_press_into_a_secret_field_needs_no_grant(tab):
    press = "k => TrustyPages.pagePress(null, k, [])"
    tab.evaluate(FOCUS, "pw")
    assert tab.evaluate(press, "ArrowLeft") == {"ok": True}
    assert tab.evaluate(press, "x") == {"ok": True}
    assert tab.evaluate(VALUE, "pw") != "leak-pw"


# #12437: a frame-scoped ref types into a cross-origin child's secret field with no grant.
def test_a_cross_origin_child_secret_field_types_by_ref(tab):
    frame = child(tab)
    ref = refs(frame)["frame-pw"]["ref"]
    assert type_into(frame, ref, "s") == {"ok": True}
    assert frame.evaluate("() => document.querySelector('[aria-label=frame-pw]').value") == "s"


def focus_answer(tab, at):
    return tab.evaluate("p => TrustyPages.pageFocus(p)", tab.evaluate(POINT, at))


# #12437: the focus check answers ok for a secret field and a plain one alike.
@pytest.mark.parametrize("name", ["pw", "otp-edit", "shadow-pw", "frame-pw", "user", "frame-user"])
def test_focus_check_accepts_the_focused_field(tab, name):
    tab.evaluate(FOCUS, name)
    assert focus_answer(tab, name) == {"ok": True}


def test_focus_inside_an_object_document_is_accepted(tab):
    tab.evaluate(FOCUS, "object-pw")
    assert focus_answer(tab, "object-pw") == {"ok": True}


# #12246: a focus that does not hold the click point (it lagged the click or moved after it) refuses.
def test_focus_that_does_not_hold_the_click_point_refuses(tab):
    tab.evaluate(FOCUS, "user")
    assert focus_answer(tab, "pw") == {"error": "NotTypable"}
    assert focus_answer(tab, "user") == {"ok": True}


# #12246 rescope: a frame owner whose document is unreadable holds a focus the check cannot follow.
@pytest.mark.parametrize("owner", ["cross", "xobj"])
def test_focus_on_an_unreadable_frame_owner_refuses(tab, owner):
    if owner == "cross":
        child(tab).evaluate("() => document.querySelector('[aria-label=frame-user]').focus()")
    else:
        tab.evaluate("() => document.getElementById('xobj').focus()")
    assert tab.evaluate("() => document.activeElement.id") == owner
    assert focus_answer(tab, owner) == {"error": "NotTypable"}


def test_a_press_on_an_unreadable_frame_owner_refuses(tab):
    frame = child(tab)
    frame.evaluate("() => document.querySelector('[aria-label=frame-user]').focus()")
    for key in ["x", "Enter"]:
        got = tab.evaluate("k => TrustyPages.pagePress(null, k, [])", key)
        assert got == {"error": "NotTypable"}, key
    assert frame.evaluate("() => document.querySelector('[aria-label=frame-user]').value") == "plain-frame-user"


def test_no_name_or_find_match_carries_secret_content(tab):
    read = tab.main_frame.evaluate("() => JSON.stringify(TrustyPageRead.pageRead(512, {}))")
    assert "leak-" not in read
    for terms in [{"name": "leak"}, {"text": "leak-unlabelled"}, {"text": "leak-row"}]:
        found = tab.evaluate("t => TrustyPageRead.pageFind(t)", terms)
        assert found["matches"] == [], (terms, found)
    row = tab.evaluate("() => TrustyPageRead.pageFind({name:'Row button'})")["matches"]
    assert len(row) == 1 and "leak-" not in str(row), row


def test_include_text_redacts_secret_editing_hosts(tab):
    text = tab.evaluate("() => TrustyPageRead.pageRead(512, {include_text:true}).text")
    assert "Plain marker text" in text
    assert "leak-" not in text, text


# #12777: the top read covers the open shadow root and the same-origin frame; the child is the cross-origin one.
def test_a_secret_field_carries_no_attributes(tab):
    top = tab.main_frame.evaluate("() => TrustyPageRead.pageRead(512, {attributes:true})")["elements"]
    boxes = tab.evaluate("() => TrustyPageRead.pageFind({role:'textbox', limit:50, attributes:true})")["matches"]
    inner = child(tab).evaluate("() => TrustyPageRead.pageRead(512, {attributes:true})")["elements"]
    for entries, plain, secret in [(top, ["user", "frame-user"], [*SECRET, "cc-month"]),
                                   (boxes, ["user", "frame-user"], SECRET),
                                   (inner, ["frame-user"], ["frame-pw"])]:
        by_name = {e["name"]: e for e in entries}
        for name in plain:
            assert (by_name[name]["class"], by_name[name]["id"]) == ("plain-class", "plain-id"), by_name[name]
        for name in secret:
            assert not {"class", "id", "attributes_cut"} & by_name[name].keys(), by_name[name]
        assert "leak-" not in str(entries), entries
    assert any(e["tag"] == "option" for e in top), top


def test_the_two_classifier_copies_are_identical():
    block = re.compile(r"const SECRET = \[.*?\n\s*return false;\n\s*\};", re.S)
    copies = [re.sub(r"\s+", " ", m) for name in ["pages.js", "pages_read.js"]
              for m in block.findall((EXTENSION / name).read_text())]
    assert len(copies) == 2, copies  # #12437: pageFocus no longer classifies
    assert len(set(copies)) == 1


def test_a_secret_input_value_is_not_stripped_from_text(tab):
    text = tab.evaluate("() => TrustyPageRead.pageRead(512, {include_text:true}).text")
    assert "Order 7777 shipped" in text, text
