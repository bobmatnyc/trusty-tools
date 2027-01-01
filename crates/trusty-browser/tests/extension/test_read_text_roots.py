"""The text of open shadow roots and same-origin frames in page_read, in headless Chromium (#14810).

Why: `include_text` returned the top document's innerText only, which holds neither a shadow root's own content
nor a frame's document, and the reply looked complete. Which text a page draws, only a real browser knows.
What: injects the shipped extension/pages_read.js into inline pages and reads them. test_read_text_frames.py has the
cases with cross-origin frames and the shipped extension.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_read_text_roots.py
"""

import base64
import json
import re
import time
from pathlib import Path
from urllib.parse import quote

import pytest

from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

SCRIPT = Path(__file__).resolve().parents[2] / "extension" / "pages_read.js"
# Shadow roots and same-origin frames are built from <template data-shadow> and <iframe srcdoc>, nested ones too.
BUILD = """() => {
  const build = root => {
    for (const t of [...root.querySelectorAll("template[data-shadow]")]) {
      const shadow = t.parentElement.attachShadow({mode:t.dataset.shadow});
      shadow.append(t.content.cloneNode(true));
      t.remove();
      build(shadow);
    }
  };
  build(document);
}"""


@pytest.fixture(scope="module")
def browser():
    with sync_api.sync_playwright() as driver:
        chromium = driver.chromium.launch(args=with_keychain())
        try:
            yield chromium
        finally:
            chromium.close()


@pytest.fixture()
def show(browser):
    """Load `body` in a page with the shipped reader; returns the page."""
    opened = []

    def load(body):
        tab = browser.new_page(viewport={"width": 1000, "height": 800})
        opened.append(tab)
        tab.set_content("<!doctype html><title>T</title><body>" + body, wait_until="load")
        for _ in range(3):  # A built shadow root can bring in a frame, which then has roots of its own.
            for frame in tab.frames:
                frame.evaluate(BUILD)
            tab.wait_for_timeout(50)
        tab.add_script_tag(path=str(SCRIPT))
        return tab

    yield load
    for tab in opened:
        tab.close()


def read(tab, **options):
    return tab.evaluate("o => TrustyPageRead.pageRead(512, {include_text:true, ...o})", options)


def shadow(content, mode="open", light="", attrs=""):
    return f'<div {attrs}><template data-shadow="{mode}">{content}</template>{light}</div>'


def framed(content, attrs=""):
    return f'<iframe {attrs} srcdoc="{content.replace(chr(34), "&quot;")}"></iframe>'


def test_each_entered_root_gives_its_text_once_after_a_marker(show):
    tab = show("<p>TOP</p>" + shadow("<p>SHADOW-A</p>" + shadow("<p>NESTED</p>") + framed("<p>FRAME-IN-SHADOW</p>"))
               + framed("<p>FRAME</p>") + "<p>END</p>")
    result = read(tab)
    assert result["text"] == (
        "TOP\n\nEND\n\n[within shadow #1]\nSHADOW-A\n\n[within shadow/shadow #2]\nNESTED\n\n"
        "[within shadow/iframe #3]\nFRAME-IN-SHADOW\n\n[within iframe #4]\nFRAME"), result["text"]
    assert "text_omitted" not in result and result["truncated"] is False
    assert read(tab)["text"] == result["text"]
    assert read(tab, include_text=False)["text"] == ""


def test_slotted_text_comes_once_and_fallback_only_when_drawn(show):
    tab = show(shadow("<h2>CARD</h2><slot></slot><slot name=empty>FALLBACK</slot><slot name=used>UNUSED</slot>",
                      light="<p>SLOTTED</p><i slot=used>USED</i><b slot=none>UNSLOTTED</b>"))
    text = read(tab)["text"]
    for word in ["CARD", "SLOTTED", "FALLBACK", "USED"]:
        assert len(re.findall(rf"\b{word}\b", text)) == 1, (word, text)
    assert "UNUSED" not in text and "UNSLOTTED" not in text, text


def test_text_directly_in_a_shadow_root_reads_as_the_page_shows_it(show):
    tab = show(shadow("Direct\n   text<b> bold</b> tail <i> it </i> end<br>next line<div>BLOCK</div>after"
                      "<svg width=90 height=20><title>SVG-TITLE</title><text y=15>SVG-TEXT</text></svg>"))
    assert read(tab)["text"] == ("[within shadow #1]\nDirect text bold tail it end\nnext line\nBLOCK\nafterSVG-TEXT")


HIDDEN = ("<style>LEAK-STYLE{}</style><script>'LEAK-SCRIPT'</script><template>LEAK-TEMPLATE</template>"
          "<noscript>LEAK-NOSCRIPT</noscript><p style='display:none'>LEAK-NONE</p>"
          "<p style='visibility:hidden'>LEAK-INVISIBLE</p><p>SHOWN</p>")


@pytest.mark.parametrize("wrap", [shadow, framed], ids=["shadow", "frame"])
def test_no_undrawn_text_comes_from_an_entered_root(show, wrap):
    text = read(show(wrap(HIDDEN)))["text"]
    assert "SHOWN" in text and "LEAK" not in text, text


def test_no_text_comes_from_a_root_that_is_not_shown(show):
    inner = "LEAK-DIRECT<p>LEAK-CHILD</p>" + shadow("LEAK-DEEP<p>LEAK-DEEPER</p>")
    contents = 'style="display:contents"'
    tab = show("<p>TOP</p>" + shadow(inner, attrs='style="display:none"')
               + '<div style="display:none">' + shadow(inner, attrs=contents) + "</div>"
               + shadow(inner, attrs='style="visibility:hidden"')
               + shadow(inner, attrs='style="content-visibility:hidden"')
               + "<details><summary>SUM</summary>" + shadow(inner) + framed("<p>LEAK-CLOSED</p>" + framed("LEAK-X"))
               + "</details>" + shadow("<p>HOST</p>", light=shadow(inner, attrs=contents))
               + shadow("<p>CONTENTS</p>direct", attrs=contents))
    result = read(tab)
    assert "LEAK" not in result["text"], result["text"]
    assert "HOST" in result["text"] and "CONTENTS\ndirect" in result["text"]
    assert result["text_omitted"] == [{"kind": "hidden_frame", "count": 1}]


SECRETS = ('<input type="password" value="LEAK-PW"><input autocomplete="one-time-code" value="LEAK-OTP">'
           '<input autocomplete="cc-number" value="LEAK-CARD"><textarea autocomplete="cc-csc">LEAK-CSC</textarea>'
           '<div contenteditable="true" autocomplete="one-time-code">LEAK-EDIT</div>'
           '<section>Code: <span contenteditable="true" autocomplete="new-password">LEAK-SPAN</span></section>'
           '<select autocomplete="cc-exp-month" size="3"><option>LEAK-04</option><option selected>LEAK-05</option></select>'
           '<p>PLAIN</p>and <i><b contenteditable="true" autocomplete="one-time-code"> LEAK-SPACE</b></i>')


@pytest.mark.parametrize("wrap", [shadow, framed, lambda s: shadow(framed(shadow(s)))],
                         ids=["shadow", "frame", "shadow-frame-shadow"])
def test_every_secret_stays_withheld_in_each_root(show, wrap):
    result = read(show(wrap(SECRETS)))
    assert "PLAIN" in result["text"] and "Code:" in result["text"]
    assert "LEAK" not in result["text"], result["text"]
    assert not any("LEAK" in str(e.get("value")) + e["name"] for e in result["elements"]), result["elements"]


def test_a_root_inside_a_secret_field_gives_no_text(show):
    tab = show("<p>TOP</p>" + shadow("<b>LEAK-A</b>", attrs='autocomplete="one-time-code"')
               + '<div contenteditable="true" autocomplete="cc-number"><span>' + shadow("LEAK-B" + framed("LEAK-C"))
               + "</span></div>")
    assert read(tab)["text"] == "TOP"


def test_a_scoped_read_covers_the_roots_of_its_scope_only(show):
    tab = show("<p>OUTSIDE</p>" + shadow("<p>OTHER</p>")
               + '<div role="button">SCOPE' + shadow("<p>IN-SHADOW</p>" + framed("<p>IN-FRAME</p>")) + "</div>"
               + shadow('<button style="display:block">DEEP' + shadow("<p>DEEPER</p>") + "</button>"))
    refs = {e["name"]: e["ref"] for e in read(tab)["elements"]}
    assert read(tab, scope_ref=refs["SCOPE"])["text"] == (
        "SCOPE\n\n[within shadow #1]\nIN-SHADOW\n\n[within shadow/iframe #2]\nIN-FRAME")
    assert read(tab, scope_ref=refs["DEEP"])["text"] == "DEEP\n\n[within shadow/shadow #1]\nDEEPER"


def test_a_scope_hidden_since_its_ref_gives_no_text(show):
    tab = show("<button>LEAK-ONE</button>" + framed("<button>LEAK-TWO</button>"))
    refs = {e["name"]: e["ref"] for e in read(tab)["elements"]}
    tab.evaluate("() => { document.querySelector('iframe').style.visibility = 'hidden'; }")
    assert read(tab, scope_ref=refs["LEAK-TWO"])["text"] == ""
    tab.evaluate("() => { document.querySelector('button').style.display = 'none'; }")
    result = read(tab, scope_ref=refs["LEAK-ONE"])
    assert result["text"] == "", result


def test_text_not_collected_is_counted_without_a_cut(show):
    tab = show("<p>TOP</p>" + framed("<p>LEAK-1</p>", 'style="display:none"')
               + framed("<p>LEAK-2</p>", 'style="visibility:hidden"') + '<iframe style="display:none"></iframe>'
               + framed("<p>LEAK-3</p>", "sandbox") + shadow(framed("<p>LEAK-4</p>", "sandbox")))
    result = read(tab)
    assert result["text"] == "TOP"
    assert result["text_omitted"] == [{"kind": "hidden_frame", "count": 2}, {"kind": "unreadable_frame", "count": 2}]
    assert result["truncated"] is False
    assert "text_omitted" not in read(tab, include_text=False)


@pytest.mark.parametrize("limit", [1000, 5000])
def test_the_bound_holds_with_many_roots(show, limit):
    tab = show("".join(shadow(f"<p>ROOT-{i} é</p><button>B{i}</button>") for i in range(300))
               + framed("<p>x</p>", "sandbox"))
    result = read(tab, max_chars=limit)
    assert len(json.dumps(result, separators=(",", ":"), ensure_ascii=False).encode()) <= limit
    assert result["truncated"] is True and "ROOT-0" in result["text"]
    assert result["text_omitted"] == [{"kind": "unreadable_frame", "count": 1}]


def test_a_large_page_with_many_shadow_roots_reads_quickly(show):
    tab = show('<main id="m"></main>')
    tab.evaluate("""() => { for (let i = 0; i < 5000; i++) {
      const host = m.appendChild(document.createElement("div"));
      host.attachShadow({mode:"open"}).innerHTML = "<style>p{margin:0}</style><p>Row " + i + "</p><b>x</b><i>y</i>";
    } }""")
    started = time.monotonic()
    plain = read(tab, include_text=False)
    middle = time.monotonic()
    result = read(tab)
    ended = time.monotonic()
    print(f"plain {middle - started:.2f} s, with text {ended - middle:.2f} s")
    assert plain["text"] == "" and "[within shadow #5000]" not in result["text"] and result["truncated"] is True
    assert ended - middle < 5


# #14812: the review's pages. S marks a secret field.
S = 'contenteditable="true" autocomplete="one-time-code"'
AREA = '<textarea autocomplete="one-time-code">hunter2x</textarea>'


@pytest.mark.parametrize("content", [
    AREA + "<p>MIR hunter2x</p>", f"<div {S}>hunter2x</div>MIR hunter2x", f"<b {S}> hunter2x</b><p>MIR hunter2x</p>",
    f"<div>{AREA}<p>MIR hunter2x</p></div>", f"MIR hunter2x<svg><text y=9>hunter2x</text></svg>{AREA}",
])
@pytest.mark.parametrize("wrap", [shadow, framed, str], ids=["shadow", "frame", "light"])
def test_a_secret_repeated_in_its_root_is_withheld(show, wrap, content):
    text = read(show(wrap(content)))["text"]
    assert "MIR" in text and "hunter" not in text, text


@pytest.mark.parametrize("wrap", [shadow, framed, str], ids=["shadow", "frame", "light"])
def test_a_short_secret_does_not_break_up_a_longer_one(show, wrap):
    for fields in ["1", "123456"], ["01", "0", "123456"]:
        tab = show(wrap("<section>" + "".join(f"<div {S}>{f}</div>" for f in fields) + "<p>PLAIN 123456</p></section>"))
        text = read(tab)["text"]
        assert "PLAIN" in text and not re.search("[0-9]", text.replace("#1]", "")), text


def test_a_scope_inside_a_secret_host_gives_no_text(show):
    tab = show(shadow("<button>CODE</button>", attrs='autocomplete="one-time-code"'))
    ref = next(e["ref"] for e in read(tab)["elements"] if e["name"] == "CODE")
    assert read(tab, scope_ref=ref)["text"] == ""


def test_a_scoped_read_withholds_a_secret_of_its_root(show):
    tab = show(shadow(AREA + "<div role=button>MIR hunter2x</div>"))
    ref = next(e["ref"] for e in read(tab)["elements"] if e["name"].startswith("MIR"))
    assert read(tab, scope_ref=ref)["text"].strip() == "MIR"


@pytest.mark.parametrize("wrap", [shadow, framed, str], ids=["shadow", "frame", "light"])
@pytest.mark.parametrize("around", ["{}", "<p>before {} after</p>"], ids=["direct", "nested"])
def test_svg_definitions_give_no_text(show, wrap, around):
    names = ["defs", "symbol", "clipPath", "mask", "pattern", "marker"]
    svg = "<svg width=90 height=20>" + "".join(f"<{n}><text>HID</text></{n}>" for n in names) + "<text y=9>ok</text></svg>"
    text = read(show(wrap(around.format(svg))))["text"]
    assert "HID" not in text and text.count("ok") == 1, text


# #14812: the drawn text of such a field is neither its innerText nor its textContent, so no removal of those finds it.
@pytest.mark.parametrize("field", [
    f"<div {S}>12<svg width=9 height=9><defs><text>x</text></defs></svg>34<b>56</b></div>",
    f"<div {S}>12<svg width=9 height=9><symbol><text>x</text></symbol></svg><div>34<p>56</p></div><div>78</div></div>",
    f"<section><p {S}>12<b>34<svg width=9 height=9><mask><text>x</text></mask><text y=9>56</text></svg></b>78</p></section>",
], ids=["defs", "symbol-blocks", "nested"])
@pytest.mark.parametrize("wrap", [str, shadow, framed, lambda s: shadow(framed(s))], ids=["light", "shadow", "frame", "shadow-frame"])
def test_a_secret_field_with_undrawn_svg_text_gives_nothing(show, wrap, field):
    text = read(show(wrap("<p>a</p>" + field + "<p>z</p>")))["text"].replace("#1]", "").replace("#2]", "").strip()
    assert "a" in text and text.endswith("z") and not re.search("[0-9x]", text), text


@pytest.mark.parametrize("wrap", [str, shadow, framed], ids=["light", "shadow", "frame"])
def test_the_drawn_text_of_a_secret_field_is_withheld_where_its_root_repeats_it(show, wrap):
    field = f"<div {S}>12<svg width=9 height=9><defs><text>x</text></defs></svg>34<b>56</b></div>"
    text = read(show(wrap(field + "<p>MIR 123456</p>")))["text"].replace("#1]", "")
    assert "MIR" in text and not re.search("[0-9]", text), text


@pytest.mark.parametrize("wrap", [str, shadow], ids=["light", "shadow"])
def test_a_secret_body_or_wrapper_with_undrawn_svg_text_gives_nothing(show, wrap):
    tab = show(wrap("12<svg width=9 height=9><defs><text>x</text></defs></svg>34<b>56</b>"))
    tab.evaluate("""() => { const el = document.querySelector("body > div") ?? document.body;
      el.setAttribute("autocomplete", "one-time-code"); el.contentEditable = "true"; }""")
    assert read(tab)["text"] == ""


def test_a_shown_object_is_counted(show):
    tab = show('<object type="text/html" data="about:blank" width=200 height=80></object>'
               '<object type="text/html" data="about:blank" style="display:none"></object>')
    assert read(tab)["text_omitted"] == [{"kind": "unreadable_frame", "count": 1}]


# #14812: a secret of one root stays out of the text of every other root; `where` is the number of MIR texts.
FIELDS = {"textarea": AREA, "editable": f"<div {S}>hunter2x</div>",
          "select": '<select autocomplete="cc-exp-month" size=2><option>hunter</option><option>2x</option></select>'}
MIRROR = "<p>MIR hunter2x</p>"


@pytest.mark.parametrize("field", FIELDS.values(), ids=FIELDS.keys())
@pytest.mark.parametrize("build, where", [
    (lambda f, m: f + shadow(m), 1), (lambda f, m: shadow(f) + m, 1), (lambda f, m: shadow(f) + shadow(m), 1),
    (lambda f, m: f + shadow(m + shadow(m)), 2), (lambda f, m: shadow(m + shadow(f)) + m, 2),
    (lambda f, m: f + framed(m), 1), (lambda f, m: framed(f) + m, 1), (lambda f, m: framed(f) + framed(m), 1),
    (lambda f, m: f + framed(m + shadow(m)), 2), (lambda f, m: shadow(framed(shadow(f))) + m + shadow(m), 2),
], ids=["document-to-root", "root-to-document", "root-to-sibling", "document-to-nested", "nested-to-outer",
        "document-to-frame", "frame-to-document", "frame-to-sibling", "document-to-root-in-frame", "deep-to-all"])
def test_a_secret_repeated_in_another_root_is_withheld(show, build, where, field):
    mirror = "<p>MIR hunter<br>2x</p>" + "<p>MIR hunter2x</p>" if "<select" in field else MIRROR
    text = read(show(build(field, mirror)))["text"]
    # The parts of a select are its whole list, as its innerText and as its textContent, never one option.
    assert text.count("MIR") == where * mirror.count("MIR") and "hunter" not in text, text


@pytest.mark.parametrize("style", ["display:none", "visibility:hidden"])
def test_a_secret_of_a_hidden_frame_is_withheld_elsewhere(show, style):
    text = read(show(framed(AREA, f'style="{style}"') + MIRROR + shadow(MIRROR)))["text"]
    assert text.count("MIR") == 2 and "hunter" not in text, text


def test_a_short_secret_of_one_root_does_not_break_up_a_longer_one_of_another(show):
    fields = [f"<div {S}>{value}</div>" for value in ["1", "123456", "34"]]
    text = read(show(fields[0] + shadow(fields[1]) + framed(fields[2]) + "<p>PLAIN 123456</p>"
                     + shadow("<p>PLAIN 123456</p>")))["text"]
    assert text.count("PLAIN") == 2 and not re.search("[0-9]", text.replace("#1]", "")), text


def test_a_scoped_read_withholds_a_secret_of_another_root(show):
    tab = show(shadow(AREA) + "<div role=button>MIR hunter2x" + shadow(MIRROR) + "</div>")
    ref = next(e["ref"] for e in read(tab)["elements"] if e["name"].startswith("MIR"))
    text = read(tab, scope_ref=ref)["text"]
    assert text.count("MIR") == 2 and "hunter" not in text, text


# #14812: a copy is often drawn with other white space than the field holds. Each secret is unlike its copy.
def one_time(value):
    return f'<textarea autocomplete="one-time-code">{value}</textarea>'


@pytest.mark.parametrize("secret, copy", [
    ("8841-2210\n5573-9012", "8841-2210\n5573-9012"), ("8841  2210", "8841  2210"), ("8841&nbsp;2210", "8841 2210"),
    ("8841 2210", "8841&nbsp;2210"), ("8841 2210", "8841&#x2003;&#x202f;2210"), ("8841 2210", "8841<br><br>2210"),
    ("8841 2210", "88412210"),
], ids=["line-break", "double-space", "no-break-in-field", "no-break-in-copy", "unicode-spaces", "br-in-copy", "none-in-copy"])
@pytest.mark.parametrize("build", [
    lambda f, m: f + m, lambda f, m: f + shadow(m), lambda f, m: shadow(f) + m, lambda f, m: f + framed(m),
    lambda f, m: framed(f) + m, lambda f, m: shadow(framed(f)) + shadow(m),
], ids=["document", "document-to-root", "root-to-document", "document-to-frame", "frame-to-document", "frame-to-root"])
def test_a_secret_repeated_with_other_white_space_is_withheld(show, build, secret, copy):
    text = read(show(build(one_time(secret), f"<p>MIR {copy} END</p>")))["text"]
    assert re.search(r"MIR\s+END", text) and not re.search("[0-9]{2}", text), text


def test_a_no_break_space_directly_in_a_shadow_root_is_withheld(show):
    text = read(show(one_time("8841&nbsp;2210") + shadow("MIR 8841&nbsp;2210 END")))["text"]
    assert re.search(r"MIR\s+END", text) and "8841" not in text, text


@pytest.mark.parametrize("content", ["8841-2210<br>5573-9012", "<p>8841-2210</p><p>5573-9012</p>"], ids=["br", "blocks"])
@pytest.mark.parametrize("style", ["display:none", "visibility:hidden"])
@pytest.mark.parametrize("wrap", [str, shadow, framed], ids=["document", "shadow", "frame"])
def test_a_secret_broken_by_elements_in_a_hidden_frame_is_withheld(show, wrap, style, content):
    copies = "<p>MIR 8841-2210<br>5573-9012 END</p><p>MIR 8841-2210 5573-9012 END</p>"
    text = read(show(framed(f"<div {S}>{content}</div>", f'style="{style}"') + wrap(copies)))["text"]
    assert len(re.findall(r"MIR\s+END", text)) == 2 and "8841" not in text and "5573" not in text, text


@pytest.mark.parametrize("secret, before, after", [
    ("12", "a 1 2 b 1\n2 c 12 d", "a 1 2 b 1\n2 c  d"), ("8841 2210", "x \n  8841\n 2210  \n y  z", "x \n    \n y  z"),
    ("  \n&nbsp;", "a  b\n c", "a  b\n c"),
], ids=["no-space-in-secret", "text-around", "only-white-space"])
def test_white_space_counts_only_where_the_secret_has_it(show, secret, before, after):
    assert read(show(one_time(secret) + f"<pre>{before}</pre>"))["text"] == after


def test_a_long_repetitive_secret_does_not_slow_a_read(show):
    tab = show('<textarea autocomplete="one-time-code"></textarea><p></p>')
    tab.evaluate("""() => { document.querySelector("textarea").value = "a".repeat(100000);
      document.querySelector("p").textContent = "a".repeat(250000); }""")
    started = time.monotonic()
    assert read(tab)["text"].strip() == ""
    assert time.monotonic() - started < 3


# #14812: getClientRects can answer boxes for text that its element skips: always in a newer Chromium, in an older one
# only once that text was laid out. Asking for the boxes first makes both answer them.
SKIPS = 'style="content-visibility:hidden"'
CONTENTS = 'style="display:contents"'
UNDRAWN = "<svg width=9 height=9><defs><text>x</text></defs></svg>"
FAQ = f"<details><summary>SUM</summary>LEAK<p>See {UNDRAWN}</p></details>"


def slotted(box):
    """Text and an icon that a host slots into `box`, a part of its shadow root."""
    return shadow(box.format("<slot></slot>"), light="LEAK" + UNDRAWN)


@pytest.mark.parametrize("body", [
    shadow("LEAK", attrs=SKIPS), f"<div {SKIPS}>LEAK{UNDRAWN}</div>",
    f"<div {SKIPS}>" + shadow("LEAK", attrs=CONTENTS) + "</div>",
    "<details><summary>SUM</summary>" + shadow("LEAK", attrs=CONTENTS) + "</details>", framed(shadow("LEAK", attrs=SKIPS)),
    FAQ, shadow(FAQ), slotted(f"<div {SKIPS}>{{}}</div>"), slotted("<details><summary>SUM</summary>{}</details>"),
    slotted('<div style="visibility:hidden">{}</div>'),
    f"<details {CONTENTS}><summary>SUM</summary>" + shadow("LEAK", attrs=CONTENTS) + "</details>", framed("LEAK", SKIPS),
], ids=["root", "undrawn-svg", "contents-host", "closed-details", "root-in-frame", "details-icon", "details-icon-in-root",
        "slot-skipped", "slot-in-details", "slot-invisible", "contents-details", "frame"])
def test_text_directly_in_an_element_that_skips_its_content_is_withheld(show, body):
    tab = show("<p>TOP</p>" + body)
    boxes = tab.evaluate("""() => { let boxes = 0;
      const go = root => { for (const el of [root, ...root.querySelectorAll("*")]) {
        for (const node of el.childNodes) if (node.data === "LEAK") {
          const range = node.ownerDocument.createRange();
          range.selectNodeContents(node);
          boxes += range.getClientRects().length;
        }
        if (el.shadowRoot) go(el.shadowRoot);
        if (el.contentDocument) go(el.contentDocument);
      } };
      go(document);
      return boxes; }""")
    assert boxes > 0, "the text has no box, so this page proves nothing"
    text = read(tab)["text"]
    assert "TOP" in text and "LEAK" not in text, text


def test_a_scoped_read_leaves_out_the_text_of_a_closed_details(show):
    tab = show('<div role="button" aria-label="SCOPE">TOP' + FAQ + "</div>")
    ref = next(e["ref"] for e in read(tab)["elements"] if e["name"] == "SCOPE")
    text = read(tab, scope_ref=ref)["text"]
    assert "TOP" in text and "LEAK" not in text, text


# Where the property has no effect, and a closed <details> whose content the page shows by its own CSS.
FORCED = "<style>details::details-content{content-visibility:visible}</style>"


@pytest.mark.parametrize("body", [
    *(shadow("SEEN", attrs=f'style="display:{display};content-visibility:hidden"')
      for display in ["table", "inline-table", "ruby", "ruby-text"]),
    FORCED + "<details><summary>SUM</summary>" + shadow("SEEN", attrs=CONTENTS) + "</details>",
    "<p>" + shadow("SEEN", attrs='style="display:inline;content-visibility:hidden"') + "</p>",
    '<div style="display:table">' + shadow("SEEN", attrs='style="display:table-row;content-visibility:hidden"') + "</div>",
    '<p style="height:9000px"></p>' + shadow("SEEN", attrs='style="content-visibility:auto"'),
    "<details open><summary>SUM</summary>" + shadow("SEEN", attrs=CONTENTS) + "</details>",
    f"<details><summary {CONTENTS}>" + shadow("SEEN", attrs=CONTENTS) + "</summary>x</details>",
], ids=["table", "inline-table", "ruby", "rt", "forced-details", "inline", "table-row", "auto", "open-details", "summary"])
def test_text_that_its_element_does_not_skip_stays(show, body):
    assert "SEEN" in read(show(body))["text"]


def test_a_skipped_secret_is_withheld_where_the_page_repeats_it(show):
    text = read(show(f"<div {S} {SKIPS}>12{UNDRAWN}34</div><p>MIR 1234</p>"))["text"]
    assert "MIR" in text and "1234" not in text, text


# #14812: what the page paints decides, not a list of the ways to hide text. RED text is looked for in a screenshot.
BLACK = '<summary style="color:black">s</summary>'
BOXES = {
    "plain": "<div>{}</div>", "none": '<div style="display:none">{}</div>', "invisible": '<div style="visibility:hidden">{}</div>',
    **{f"skips-{display}": f'<div style="display:{display};content-visibility:hidden">{{}}</div>'
       for display in ["block", "inline", "flex", "table", "ruby"]},
    "details": f"<details>{BLACK}{{}}</details>", "open": f"<details open>{BLACK}{{}}</details>",
    "contents-details": f"<details {CONTENTS}>{BLACK}{{}}</details>",
    "forced-details": FORCED + f"<details>{BLACK}{{}}</details>",
}
RED = 'style="color:red"'
PIECES = {
    "text": lambda box: f"<div {RED}>" + box.replace("{}", "TOKEN") + "</div>",
    "icon": lambda box: f"<div {RED}>" + box.replace("{}", "TOKEN" + UNDRAWN) + "</div>",
    "root": lambda box: box.replace("{}", shadow("TOKEN", attrs=RED)),
    "contents-host": lambda box: box.replace("{}", shadow("TOKEN", attrs='style="color:red;display:contents"')),
    "slotted": lambda box: shadow(box.replace("{}", "<slot></slot>"), light="TOKEN" + UNDRAWN, attrs=RED),
    "in-root": lambda box: shadow(f"<div {RED}>" + box.replace("{}", "TOKEN" + UNDRAWN) + "</div>"),
}
PAINTED = """async png => {
  const image = new Image();
  image.src = "data:image/png;base64," + png;
  await image.decode();
  const canvas = Object.assign(document.createElement("canvas"), {width:image.width, height:image.height});
  const context = canvas.getContext("2d");
  context.drawImage(image, 0, 0);
  const {data} = context.getImageData(0, 0, canvas.width, canvas.height);
  let red = 0;
  for (let i = 0; i < data.length; i += 4) if (data[i] > 200 && data[i + 1] < 90 && data[i + 2] < 90) red++;
  return red > 3;
}"""


def test_a_read_returns_a_text_exactly_when_the_page_paints_it(browser):
    pages = {f"{piece} {box}": make(html) for piece, make in PIECES.items() for box, html in BOXES.items()}
    pages |= {"frame " + style: framed(f"<p {RED}>TOKEN</p>", f'style="{style}"')
              for style in ["", "display:none", "visibility:hidden", "content-visibility:hidden"]}
    tab, seen, wrong = browser.new_page(viewport={"width": 400, "height": 250}), 0, []
    try:
        for name, body in pages.items():
            tab.set_content("<!doctype html><title>T</title><body>" + body, wait_until="load")
            tab.evaluate(BUILD)
            tab.evaluate("() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))")
            painted = tab.evaluate(PAINTED, base64.b64encode(tab.screenshot()).decode())
            tab.add_script_tag(path=str(SCRIPT))
            seen += painted
            if ("TOKEN" in read(tab)["text"]) != painted:
                wrong.append(f"{name}: {'lost' if painted else 'hidden text returned'}")
    finally:
        tab.close()
    assert 0 < seen < len(pages) and not wrong, (seen, len(pages), wrong)


# #14812: white space where a line wraps has no box, but it still parts the words beside it.
NARROW = 'style="width:70px;font:16px Arial"'


@pytest.mark.parametrize("between, joined", [
    (" ", "Total 12 34 items"), ("<!-- --> <i style='display:none'>x</i>\n", "Total 12 34 items"), ("", "Total 1234 items"),
    ('<i style="visibility:hidden"> </i>', "Total 1234 items"), ("<i style='display:none'> </i>", "Total 1234 items"),
    ('<i style="display:inline-block;content-visibility:hidden"> </i>', "Total 1234 items"),
], ids=["space", "around-hidden", "none", "invisible", "undisplayed", "skipped"])
@pytest.mark.parametrize("wrap", [lambda s: shadow(s, attrs=NARROW), lambda s: f"<div {NARROW}>{s}{UNDRAWN}</div>"],
                         ids=["shadow", "undrawn-svg"])
def test_words_stay_apart_where_a_line_wraps(show, wrap, between, joined):
    assert joined in read(show(wrap(f"<a>Total 12</a>{between}<a>34 items</a>")))["text"]


def test_a_secret_is_withheld_where_its_copy_wraps_between_elements(show):
    text = read(show(one_time("8841 2210") + shadow("<b>MIR</b> <b>8841</b> <b>2210</b>", attrs='style="width:30px"')))["text"]
    assert "MIR" in text and not re.search("8841|2210", text), text


def test_the_time_of_a_read_grows_with_the_children_of_a_root_not_with_their_square(show):
    best = {}
    for count in [5000, 20000]:
        tab = show(shadow(("<div>" + "row text " * 12 + "</div>") * count))
        best[count] = min(tab.evaluate("""() => { const start = performance.now();
          TrustyPageRead.pageRead(512, {include_text:true}); return performance.now() - start; }""") for _ in range(3))
    assert best[20000] < 8 * best[5000], best  # Four times the children: about 4 times when linear, 14 when squared.


def test_a_frame_whose_document_has_no_body_is_read(show):
    tab = show("<p>TOP</p>" + framed("") + framed("<frameset cols='50%,50%'><frame><frame></frameset>", "width=400 height=200"))
    tab.evaluate("""() => { const [svg, set] = [...document.querySelectorAll("iframe")].map(f => f.contentDocument);
      const drawing = `<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60"><title>LEAK</title>
        <defs><text>LEAK</text></defs><text y="20">DRAWING</text></svg>`;
      svg.replaceChild(svg.adoptNode(new DOMParser().parseFromString(drawing, "image/svg+xml").documentElement), svg.documentElement);
      set.querySelectorAll("frame").forEach((f, i) => { f.contentDocument.body.textContent = "PANE" + i; }); }""")
    result = read(tab)
    assert all(word in result["text"] for word in ["TOP", "DRAWING", "PANE0", "PANE1"]) and "LEAK" not in result["text"], result
    assert "text_omitted" not in result


def test_a_page_that_is_an_svg_document_gives_its_shown_text(browser):
    tab = browser.new_page()
    try:
        tab.goto("data:image/svg+xml," + quote("""<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60">
          <title>LEAK</title><defs><text>LEAK</text></defs><text y="20">DRAWING</text><text style="display:none">LEAK</text>
          <text style="visibility:hidden">LEAK</text><text y="40" autocomplete="one-time-code">LEAK7</text></svg>"""))
        assert tab.evaluate("document.body") is None
        tab.evaluate("source => { (0, eval)(source); }", SCRIPT.read_text(encoding="utf-8"))
        result = read(tab)
    finally:
        tab.close()
    assert result["text"].strip() == "DRAWING" and "text_omitted" not in result, result


def test_a_hidden_frame_with_an_svg_document_is_counted(show):
    tab = show("<p>TOP</p>" + framed("", 'style="display:none"'))
    tab.evaluate("""() => { const svg = document.querySelector("iframe").contentDocument;
      const drawing = `<svg xmlns="http://www.w3.org/2000/svg"><text y="20">LEAK</text></svg>`;
      svg.replaceChild(svg.adoptNode(new DOMParser().parseFromString(drawing, "image/svg+xml").documentElement), svg.documentElement); }""")
    result = read(tab)
    assert result["text"] == "TOP" and result["text_omitted"] == [{"kind": "hidden_frame", "count": 1}], result


@pytest.mark.parametrize("tag, display", [("fieldset", "inline"), ("fieldset", "table"), ("button", "inline"), ("button", "ruby")])
def test_a_control_that_skips_its_content_gives_no_text(show, tag, display):
    text = read(show(f'<p>TOP</p><{tag} style="display:{display};content-visibility:hidden">LEAK{UNDRAWN}</{tag}>'))["text"]
    assert "TOP" in text and "LEAK" not in text, text


def test_a_form_with_a_field_named_host_keeps_its_text(show):
    assert "DIRECT" in read(show(f'<form>DIRECT{UNDRAWN}<input type="hidden" name="host"></form>'))["text"]


# #14812: `content-visibility:auto` content far below the viewport is skipped; its three elements each hold a text.
FAR = '<p style="height:9000px">TOP</p>'
SECTION = '<div style="content-visibility:auto">OWN<p>KID</p><span>TAIL</span></div>'


@pytest.mark.parametrize("body, count", [
    (FAR + SECTION, 3), (FAR + shadow(SECTION), 3), (FAR + framed(SECTION), 3), (framed(FAR + SECTION), 3),
    (FAR + shadow('<div style="content-visibility:auto"><slot></slot></div>', light="OWN<p>KID</p>"), 2),
    (shadow('<div style="content-visibility:auto"><slot></slot></div>', light="OWN<p>KID</p>") + FAR, 0),
    (FAR + SECTION.replace("</div>", UNDRAWN + "</div>"), 2), (FAR + shadow("OWN<p>KID</p>", attrs='style="content-visibility:auto"'), 1),
    (FAR + '<button style="content-visibility:auto">OWN</button>', 1),
    (SECTION + FAR, 0), (shadow(SECTION) + FAR, 0), (FAR + SECTION.replace("auto", "visible"), 0),
    (FAR + SECTION.replace("auto", "auto;visibility:hidden"), 0), (FAR + SECTION.replace("auto", "auto;display:none"), 0),
    (FAR + SECTION.replace("auto", "hidden"), 0), (FAR + SECTION.replace("<div", f"<div {S}"), 0),
    (FAR + framed(SECTION, 'style="visibility:hidden"'), 0),
    (FAR + '<div style="content-visibility:auto">' + framed("<p>KID</p>") + "</div>", 0),
], ids=["document", "root", "far-frame", "in-frame", "slotted", "slotted-on-screen", "own-text-read", "host", "button", "on-screen",
        "root-on-screen", "not-skipped", "invisible", "undisplayed", "hidden", "secret", "hidden-frame", "frame-read"])
def test_text_skipped_off_screen_is_counted(show, body, count):
    result = read(show(body))
    counts = {entry["kind"]: entry["count"] for entry in result.get("text_omitted", [])}
    assert "TOP" in result["text"] and counts.get("offscreen_text", 0) == count, result


def test_a_scoped_read_counts_the_skipped_text_of_its_scope_only(show):
    tab = show(FAR + SECTION + f'<div role="button" aria-label="SCOPE">HERE{SECTION}</div>')
    ref = next(e["ref"] for e in read(tab)["elements"] if e["name"] == "SCOPE")
    assert read(tab)["text_omitted"] == [{"kind": "offscreen_text", "count": 6}]
    assert read(tab, scope_ref=ref)["text_omitted"] == [{"kind": "offscreen_text", "count": 3}]


# #14812: a form answers each of these with its field of that name, before the property of the element.
NAMES = ["assignedSlot", "checkVisibility", "childNodes", "children", "closest", "getRootNode", "innerText", "lastChild",
         "nodeType", "parentElement", "previousSibling", "querySelector", "querySelectorAll", "shadowRoot"]


def bounded(tab):
    """A read that Chromium ends after 20 s: a reader that takes a field for the parentElement climbs in a circle."""
    session = tab.context.new_cdp_session(tab)
    answer = session.send("Runtime.evaluate", {"expression": "TrustyPageRead.pageRead(512, {include_text:true})",
                                               "returnByValue": True, "timeout": 20000})
    assert "exceptionDetails" not in answer, answer
    return answer["result"]["value"]


def form(name, attrs=""):
    return (f'<form {attrs}><input type="hidden" name="{name}">FORM<p>KID</p><p style="display:none">LEAK</p>'
            f'<p autocomplete="one-time-code">LEAK7</p>{shadow("NEST")}</form>')


@pytest.mark.parametrize("name", NAMES)
def test_a_field_name_does_not_change_the_text_of_a_page(show, name):
    def result(field):
        return bounded(show("<p>TOP</p>" + UNDRAWN + form(field) + shadow(form(field)) +
                            shadow("<slot></slot>", light=UNDRAWN + form(field, CONTENTS))))

    named = result(name)
    assert [named["text"].count(word) for word in ["TOP", "FORM", "KID", "NEST", "LEAK"]] == [1, 3, 3, 3, 0], named
    plain = result("plain")
    assert (named["text"], named.get("text_omitted")) == (plain["text"], plain.get("text_omitted"))


def test_a_form_with_a_field_named_childnodes_and_undrawn_svg_text_keeps_its_text(show):
    page = f'<form><input type="hidden" name="childNodes">FORM{UNDRAWN}<p>KID</p></form>'
    assert bounded(show("<p>TOP</p>" + page))["text"].split() == ["TOP", "FORM", "KID"]


@pytest.mark.parametrize("name", NAMES)
def test_a_field_name_hides_neither_a_secret_nor_skipped_text(show, name):
    field = f'<input type="hidden" name="{name}">'
    result = bounded(show(f'<div autocomplete="one-time-code" style="display:none">8841<form>{field}<b>2210</b></form></div>'
                          f'<p>COPY 8841 2210</p>{FAR}<form style="content-visibility:auto">OWN{field}</form>'))
    assert result["text"].split() == ["COPY", "TOP"], result
    assert result["text_omitted"] == [{"kind": "offscreen_text", "count": 1}], result


@pytest.mark.parametrize("drawn", ["form", "part"])
@pytest.mark.parametrize("name", NAMES)
def test_a_field_name_does_not_change_the_text_of_an_svg_definition(show, name, drawn):
    def text(field):
        attrs, part = ('id="d"', "WORD") if drawn == "form" else ("", '<p id="d">WORD</p>')
        return bounded(show(f'<p>TOP</p><svg width=90 height=30><defs><text>x</text><foreignObject width=90 height=30><form {attrs}>'
                            f'<input type="hidden" name="{field}">{part}</form></foreignObject></defs><use href="#d" /></svg>'))["text"]

    named = text(name)
    assert "TOP" in named and named == text("plain"), named


# #14812: <use> draws a definition elsewhere; a definition that no shown <use> draws gives no text.
SYMBOL = '<svg width=9 height=9>{}<symbol id="s"><text y=9>WORD<tspan style="display:none">LEAK</tspan></text></symbol>{}</svg>'
USE = '<svg width=90 height=30><use href="#{}" y=9 /></svg>'


@pytest.mark.parametrize("wrap", [lambda s: s, shadow], ids=["document", "root"])
@pytest.mark.parametrize("body, drawn", [
    (SYMBOL.format("", "") + USE.format("s"), True), (SYMBOL.format("<defs>", "</defs>") + USE.format("s"), True),
    (SYMBOL.format("", '<symbol id="outer"><use href="#s" /></symbol>') + USE.format("outer"), True),
    (SYMBOL.format("", ""), False), (SYMBOL.format("", "") + USE.format("other"), False),
    (SYMBOL.format("", '<symbol id="outer"><use href="#s" /></symbol>'), False),
    (SYMBOL.format("", "") + '<div style="display:none">' + USE.format("s") + "</div>", False),
    (SYMBOL.format("", "") + '<div style="visibility:hidden">' + USE.format("s") + "</div>", False),
], ids=["used", "in-defs", "through-another", "unused", "other-used", "unused-user", "undisplayed-use", "invisible-use"])
def test_a_symbol_gives_its_text_only_when_a_shown_use_draws_it(show, wrap, body, drawn):
    text = read(show("<p>TOP</p>" + wrap(body)))["text"]
    assert "TOP" in text and "LEAK" not in text and text.count("WORD") == drawn, text


# #14812: a closed root's slot is known only through chrome.dom, which a bare page lacks, so the test supplies it.
@pytest.mark.parametrize("root, light, shown", [
    (f"<div {SKIPS}><slot></slot></div>", "WORD<b>WORD</b>" + UNDRAWN, False),
    ("<details><summary>SUM</summary><slot></slot></details>", f"<span {CONTENTS}>WORD{UNDRAWN}</span>", False),
    ("<p>x</p>", f"<span {CONTENTS}>WORD{UNDRAWN}</span>", False),
    ("<p><slot></slot></p>", f"WORD<span {CONTENTS}>WORD{UNDRAWN}</span>", True),
], ids=["skipped", "closed-details", "unslotted", "shown"])
def test_light_text_that_a_closed_root_skips_is_withheld(show, root, light, shown):
    tab = show(f'<p>TOP</p><div id="host">{light}</div>')
    tab.evaluate("""html => { const host = document.getElementById("host"), root = host.attachShadow({mode:"closed"});
      root.innerHTML = html;
      globalThis.chrome = {dom:{openOrClosedShadowRoot:el => el === host ? root : null}}; }""", root)
    text = read(tab)["text"]
    assert "TOP" in text and text.count("WORD") == (2 if shown else 0), text
