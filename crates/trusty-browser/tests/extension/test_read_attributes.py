"""page_read and page_find with `attributes`, in headless Chromium (#12777).

Why: an element with no accessible name can only be told apart by its class and id, and only a real DOM shows
that an SVG's class, a form's shadowed `id` and the page's own markup are read, or left out, correctly.
What: injects the shipped extension/pages_read.js into inline pages and compares `TrustyPageRead.pageRead` and
`pageFind` with and without `attributes`.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_read_attributes.py
Test: `test_attributes_identify_an_element_without_a_name`, `test_attributes_add_only_class_and_id`,
`test_long_and_token_shaped_names_are_dropped_and_marked`, `test_attributes_stay_inside_max_chars`. Protected
fields are in test_secret_fields.py `test_a_secret_field_carries_no_attributes`.
"""

from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

SCRIPT = Path(__file__).resolve().parents[2] / "extension" / "pages_read.js"
ADDED = {"class", "id", "attributes_cut"}
BOX = 'style="width:40px;height:20px"'
NAMELESS = f"""
  <div class=" PhotoCard_trip__3xK9a
    card" id="hero" onclick="void 0" {BOX}></div>
  <svg class="icon edit" id="pen" tabindex="0" width="20" height="20"></svg>
  <form class="login" id="auth" tabindex="0"><input name="id" aria-label="field"></form>
  <div class="" tabindex="0" {BOX}></div>
"""
# Every place a page can keep a secret beside an element's class and id.
LEAKY = """
  <ul class="LEAK-list" id="LEAK-list"><li>
    <div aria-label="card" class="card" id="card" onclick="'LEAK'" data-token="LEAK" title="LEAK"
      style="background:url(data:LEAK)"><!-- LEAK --><input type="hidden" value="LEAK">
      <script>"LEAK"</script><style>.x{color:red}/* LEAK */</style>text LEAK</div></li></ul>
  <input aria-label="card password" class="LEAK" id="LEAK" type="password" value="LEAK">
  <iframe srcdoc="<p>LEAK</p>" width="50" height="50"></iframe>
"""
KEEP = ["PhotoCard_tripTitleContainer__3xK9a", "hover:bg-[#1da1f2]/50",
        "md:grid-cols-[repeat(auto-fit,minmax(0,1fr))]", "item-123e4567-e89b-12d3-a456-426614174000", "x" * 80]
DROP = ["x" * 81, "Ab1" + "Cd2" * 6, "0123456789abcdef" * 2, "eyJhbGciOi-xyz_ab"]
# Adds one shown, focusable element per [class, id].
ADD = """rows => { for (const [css, id] of rows) {
  const el = document.createElement("div");
  el.setAttribute("class", css);
  if (id) el.setAttribute("id", id);
  el.tabIndex = 0;
  el.style = "width:20px;height:5px";
  document.body.append(el);
} }"""


@pytest.fixture(scope="module")
def browser():
    with sync_api.sync_playwright() as driver:
        chromium = driver.chromium.launch(args=with_keychain())
        try:
            yield chromium
        finally:
            chromium.close()


@pytest.fixture()
def tab(browser):
    page = browser.new_page(viewport={"width": 1280, "height": 720})
    try:
        yield page
    finally:
        page.close()


def show(tab, body):
    tab.set_content(f"<!doctype html><body>{body}</body>")
    tab.add_script_tag(path=str(SCRIPT))


def read(tab, **options):
    return tab.evaluate("o => TrustyPageRead.pageRead(512, o)", options)


def find(tab, **options):
    return tab.evaluate("o => TrustyPageRead.pageFind(o)", options)


def named(entries):
    assert all(e["name"] == "" for e in entries), entries
    return [(e["tag"], e.get("class"), e.get("id"), "attributes_cut" in e) for e in entries]


def test_attributes_identify_an_element_without_a_name(tab):
    show(tab, NAMELESS)
    div = ("div", "PhotoCard_trip__3xK9a card", "hero", False)
    svg = ("svg", "icon edit", "pen", False)
    form = ("form", "login", "auth", False)
    bare = ("div", None, None, False)
    entries = [e for e in read(tab, attributes=True)["elements"] if e["tag"] != "input"]
    assert named(entries) == [div, svg, form, bare]
    assert named(find(tab, role="generic", attributes=True)["matches"]) == [div, svg, bare]
    assert named(find(tab, role="form", attributes=True)["matches"]) == [form]


def test_attributes_add_only_class_and_id(tab):
    show(tab, LEAKY)
    for ask, key in [(lambda **o: read(tab, **o), "elements"), (lambda **o: find(tab, name="card", **o), "matches")]:
        plain, asked = ask(), ask(attributes=True)
        assert [e["name"] for e in plain[key]] == ["card", "card password"]
        assert not any(ADDED & e.keys() for e in plain[key]), plain
        assert "LEAK" not in str(asked), asked
        assert (asked[key][0]["class"], asked[key][0]["id"]) == ("card", "card")
        asked[key] = [{k: v for k, v in e.items() if k not in ADDED} for e in asked[key]]
        assert asked == plain


def test_long_and_token_shaped_names_are_dropped_and_marked(tab):
    show(tab, "")
    tab.evaluate(ADD, [[f"card {name}", name] for name in KEEP + DROP])
    entries = named(read(tab, attributes=True)["elements"])
    assert entries[:len(KEEP)] == [("div", f"card {name}", name, False) for name in KEEP]
    assert entries[len(KEEP):] == [("div", "card", None, True)] * len(DROP)
    # Seven tokens of 70 characters fit in 512; the eighth is dropped whole.
    tokens = [f"{'y' * 66}-{i:03}" for i in range(10)]
    show(tab, "")
    tab.evaluate(ADD, [[" ".join(tokens), "long"]])
    result = read(tab, attributes=True)
    assert named(result["elements"]) == [("div", " ".join(tokens[:7]), "long", True)]
    assert result["truncated"] is False


def test_attributes_stay_inside_max_chars(tab):
    show(tab, "")
    tab.evaluate(ADD, [[" ".join(f"utility-{n}" for n in range(30)), f"row-{i}"] for i in range(30)])
    options = {"max_chars": 5000}
    plain = read(tab, **options)
    assert (len(plain["elements"]), plain["truncated"]) == (30, False)
    asked = read(tab, attributes=True, **options)
    size = tab.evaluate("r => new TextEncoder().encode(JSON.stringify(r)).length", asked)
    assert size <= 5000 and asked["truncated"] is True
    assert 0 < len(asked["elements"]) < 30
    assert all("class" in e and "id" in e for e in asked["elements"])
