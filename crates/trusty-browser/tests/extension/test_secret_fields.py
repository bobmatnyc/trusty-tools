"""Secret-field classification, the NotTypable refusal and the read leak, in headless Chromium (#12246).

Why: whether a field is secret depends on the computed `type`, the `autocomplete` tokens, shadow roots and
frames, which only a real DOM shows; the mocked-chrome tests return canned results.
What: serves fixtures/secret_fields.html over http on 127.0.0.1 (the cross-origin child is `child.test`,
mapped to 127.0.0.1), injects the shipped extension/pages_read.js and pages.js, and checks that a read
omits every secret value, that typing and character presses into a secret field answer NotTypable with
the field document's origin unless that exact origin is granted, and that pageFocus classifies focus.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_secret_fields.py
Test: `test_read_omits_the_value_of_every_secret_field`, `test_read_omits_a_secret_value_in_a_child_frame`,
`test_typing_into_a_secret_field_needs_a_grant_for_its_origin`, `test_a_tab_into_a_secret_field_stops_the_typing`,
`test_a_character_press_into_a_secret_field_needs_a_grant`,
`test_a_grant_for_the_top_origin_does_not_cover_a_cross_origin_child`,
`test_focus_check_classifies_the_focused_field`, `test_focus_inside_an_object_document_is_classified`,
`test_focus_on_an_unreadable_frame_owner_refuses`, `test_a_press_on_an_unreadable_frame_owner_refuses`,
`test_focus_that_does_not_hold_the_click_point_refuses`,
`test_no_name_or_find_match_carries_secret_content`,
`test_include_text_redacts_secret_editing_hosts`, `test_a_secret_input_value_is_not_stripped_from_text`,
`test_the_three_classifier_copies_are_identical`. No extension API is stubbed; the real-extension checks are in
test_secret_fields_live.py.
"""

import functools
import http.server
import re
import threading
from pathlib import Path

import pytest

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
        chromium = driver.chromium.launch(args=["--host-resolver-rules=MAP child.test 127.0.0.1"])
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


def type_into(frame, ref, text, granted):
    return frame.evaluate("([r, t, g]) => TrustyPages.pageType(r, t, g)", [ref, text, granted])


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


@pytest.mark.parametrize("name", SECRET[:-1])
def test_typing_into_a_secret_field_needs_a_grant_for_its_origin(tab, server, name):
    ref = refs(tab.main_frame)[name]["ref"]
    before = tab.evaluate(VALUE, name)
    for granted in [[], ["https://127.0.0.1"], [f"http://127.0.0.1:{server + 1}"]]:
        refused = type_into(tab, ref, "typed-secret", granted)
        assert refused == {"error": "NotTypable", "origin": top_origin(server)}, granted
        assert tab.evaluate(VALUE, name) == before
    assert type_into(tab, ref, "typed-secret", [top_origin(server)]) == {"ok": True}
    assert tab.evaluate(VALUE, name) == "typed-secret"


def test_plain_fields_type_without_a_grant(tab):
    ref = refs(tab.main_frame)["note"]["ref"]
    assert type_into(tab, ref, "hello", []) == {"ok": True}
    assert tab.evaluate(VALUE, "note") == "hello"


def test_a_tab_into_a_secret_field_stops_the_typing(tab, server):
    ref = refs(tab.main_frame)["user"]["ref"]
    refused = type_into(tab, ref, "ab\tsecret", [])
    assert refused == {"error": "NotTypable", "origin": top_origin(server)}
    assert tab.evaluate(VALUE, "pw") == "leak-pw"
    assert tab.evaluate(VALUE, "user") == "ab"


def test_a_character_press_into_a_secret_field_needs_a_grant(tab, server):
    press = "([k, g]) => TrustyPages.pagePress(null, k, [], g)"
    tab.evaluate(FOCUS, "pw")
    assert tab.evaluate(press, ["x", []]) == {"error": "NotTypable", "origin": top_origin(server)}
    assert tab.evaluate(press, ["Space", []])["error"] == "NotTypable"
    assert tab.evaluate(VALUE, "pw") == "leak-pw"
    # A key that types nothing is not refused.
    assert tab.evaluate(press, ["ArrowLeft", []]) == {"ok": True}
    assert tab.evaluate(press, ["x", [top_origin(server)]]) == {"ok": True}
    assert tab.evaluate(VALUE, "pw") != "leak-pw"


def test_a_grant_for_the_top_origin_does_not_cover_a_cross_origin_child(tab, server):
    frame = child(tab)
    ref = refs(frame)["frame-pw"]["ref"]
    other = f"http://child.test:{server}"
    assert type_into(frame, ref, "s", [top_origin(server)]) == {"error": "NotTypable", "origin": other}
    assert frame.evaluate("() => document.querySelector('[aria-label=frame-pw]').value") == "leak-frame-pw"
    assert type_into(frame, ref, "s", [other]) == {"ok": True}


def focus_answer(tab, granted, at):
    return tab.evaluate("([g, p]) => TrustyPages.pageFocus(g, p)", [granted, tab.evaluate(POINT, at)])




@pytest.mark.parametrize("name, secret", [("pw", True), ("otp-edit", True), ("shadow-pw", True),
                                          ("frame-pw", True), ("user", False), ("frame-user", False)])
def test_focus_check_classifies_the_focused_field(tab, server, name, secret):
    tab.evaluate(FOCUS, name)
    got = focus_answer(tab, [], name)
    assert got == ({"error": "NotTypable", "origin": top_origin(server)} if secret else {"ok": True})
    assert focus_answer(tab, [top_origin(server)], name) == {"ok": True}


def test_focus_inside_an_object_document_is_classified(tab, server):
    tab.evaluate(FOCUS, "object-pw")
    assert focus_answer(tab, [], "object-pw") == {"error": "NotTypable", "origin": top_origin(server)}
    assert focus_answer(tab, [top_origin(server)], "object-pw") == {"ok": True}


# #12246: a focus that does not hold the click point (it lagged the click or moved after it) is not classified.
def test_focus_that_does_not_hold_the_click_point_refuses(tab, server):
    tab.evaluate(FOCUS, "user")
    assert focus_answer(tab, [top_origin(server)], "pw") == {"error": "NotTypable", "origin": None}
    assert focus_answer(tab, [top_origin(server)], "user") == {"ok": True}


# #12246 rescope: a frame owner whose document is unreadable cannot be classified, so it is never typable.
@pytest.mark.parametrize("owner", ["cross", "xobj"])
def test_focus_on_an_unreadable_frame_owner_refuses(tab, server, owner):
    if owner == "cross":
        child(tab).evaluate("() => document.querySelector('[aria-label=frame-user]').focus()")
    else:
        tab.evaluate("() => document.getElementById('xobj').focus()")
    assert tab.evaluate("() => document.activeElement.id") == owner
    assert focus_answer(tab, [top_origin(server), f"http://child.test:{server}"], owner) == {
        "error": "NotTypable", "origin": None}


def test_a_press_on_an_unreadable_frame_owner_refuses(tab, server):
    frame = child(tab)
    frame.evaluate("() => document.querySelector('[aria-label=frame-user]').focus()")
    for key in ["x", "Enter"]:
        got = tab.evaluate("k => TrustyPages.pagePress(null, k, [], [])", key)
        assert got == {"error": "NotTypable", "origin": None}, key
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


def test_the_three_classifier_copies_are_identical():
    block = re.compile(r"const SECRET = \[.*?\n\s*return false;\n\s*\};", re.S)
    copies = [re.sub(r"\s+", " ", m) for name in ["pages.js", "pages_read.js"]
              for m in block.findall((EXTENSION / name).read_text())]
    assert len(copies) == 3, copies
    assert len(set(copies)) == 1


def test_a_secret_input_value_is_not_stripped_from_text(tab):
    text = tab.evaluate("() => TrustyPageRead.pageRead(512, {include_text:true}).text")
    assert "Order 7777 shipped" in text, text
