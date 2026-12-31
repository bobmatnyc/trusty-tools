"""Two-HTTPS-origin UAT for cross-origin iframe reads (#11301) and actions (#11808).

Why: the unit tests mock chrome.scripting; this proves page_read and page_find,
and the actions on the refs they return, against real Chromium frames, real
host permissions and real documentIds.
What: one HTTPS server with a self-signed certificate answers a.test (the top
page, embedding an iframe) and b.test (the child, labelled CHILD-LABEL-7);
Chromium maps both names to 127.0.0.1 with --host-resolver-rules and loads a
copy of the shipped extension in a persistent context. The copy differs only in
its manifest: `host_permissions` lists the origins the case grants, the one way
to hold a host permission without a user's prompt click. The commands run in
the extension's service worker through TrustyPages.commands, as the native
port would drive them.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_frames_uat.py
Test: `test_granted_child_is_read_and_found_with_attribution`,
`test_child_without_permission_is_denied`, `test_child_ref_is_refused_after_the_frame_navigates`,
`test_include_text_reads_top_and_child_text_on_a_link_heavy_page`,
`test_type_submit_and_read_back_in_a_granted_child_frame`,
`test_click_in_a_granted_child_frame_lands_trusted`,
`test_action_on_an_ungranted_child_origin_is_refused`,
`test_click_is_not_redirected_by_a_page_relaying_messages`,
`test_click_lands_in_a_transformed_child_frame`,
`test_click_the_child_misses_names_where_it_landed`,
`test_press_without_a_ref_never_lands_on_the_iframe_element`,
`test_replace_text_through_the_worker_in_the_top_page_and_a_child_frame`.
"""

import json
import shutil
import ssl
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

EXTENSION = Path(__file__).resolve().parents[2] / "extension"
LABEL = "CHILD-LABEL-7"
# #12639: pages.js `ACCESS_NEXT`, the remedy a PermissionNeeded refusal names.
ACCESS_NEXT = "Reload the Trusty Browser extension in chrome://extensions, then click Connect in its popup"


def pages(port):
    child = f"https://b.test:{port}/child"
    return {
        ("a.test", "/"): f'<title>Top</title><button>Top button</button><iframe src="{child}"></iframe>',
        # #11284: a link-heavy page whose elements alone fill a read's budget.
        ("a.test", "/links"): '<title>Links</title><p>TOP-TEXT body</p>' + "".join(
            f'<a href="/l{i}">Link number {i}</a> ' for i in range(1500)) + f'<iframe src="{child}"></iframe>',
        ("b.test", "/child"): f'<title>Child</title><form><button>{LABEL}</button><a href="/next">Next</a></form>',
        ("b.test", "/next"): "<title>Next</title><button>After navigation</button>",
        # #11808: an assistant-like widget in a cross-origin frame, offset inside the top page.
        ("a.test", "/form"): '<title>Top</title><button>Top button</button>'
        '<div style="height:400px"></div><iframe src="https://b.test:%d/form" '
        'style="width:520px;height:320px;padding:7px;border:5px solid"></iframe>' % port,
        ("b.test", "/form"): FORM,
        # #11808 review: a scaled and rotated owner iframe.
        ("a.test", "/transformed"): '<title>Top</title><div style="height:120px"></div>'
        '<iframe src="https://b.test:%d/form" style="width:520px;height:320px;border:0;'
        'transform:translate(60px,40px) scale(0.6) rotate(12deg);transform-origin:0 0"></iframe>' % port,
        # #11808 review: a page that hijacks a postMessage handshake and relays it through a sibling frame.
        # #12255: an owner the browser's input routing passes over, so a click aimed at the child lands in the top.
        ("a.test", "/inert"): '<title>Top</title><p id="log"></p><iframe src="https://b.test:%d/form" '
        'style="width:520px;height:320px;border:0;pointer-events:none"></iframe><script>addEventListener('
        '"click", e => { log.textContent = "top clicked " + e.isTrusted; }, true);</script>' % port,
        # #14053: a rich-text editor in the top page and one in a cross-origin child.
        ("a.test", "/editor"): EDITOR.replace("Child", "Top") + f'<iframe src="https://b.test:{port}/editor"></iframe>',
        ("b.test", "/editor"): EDITOR,
        ("a.test", "/spoof"): SPOOF % port,
        ("a.test", "/sibling"): SIBLING,
        # #14810: text in shadow roots and frames, driven by test_read_text_roots.py.
        ("a.test", "/roots"): ROOTS.replace("PORT", str(port)),
        ("a.test", "/same"): "<title>Same</title><p>SAME-FRAME-TEXT</p><div id=c></div><script>"
        "c.attachShadow({mode:'closed'}).innerHTML = '<p>CLOSED-IN-FRAME</p>';</script>",
        ("b.test", "/roots"): "<title>Child</title><button>Child button</button><p>CHILD-TEXT</p><div id=h></div>"
        "<iframe src='/inner'></iframe><script>h.attachShadow({mode:'open'}).innerHTML = "
        "'<p>CHILD-SHADOW-TEXT</p><input type=password value=LEAK-PW>';</script>",
        ("b.test", "/inner"): "<title>Inner</title><p>CHILD-INNER-TEXT</p>",
        **shadow_pages(port),
        ("b.test", "/unshown"): "<title>Unshown</title><button>Unshown button</button><p>LEAK-UNSHOWN-FRAME</p>",
    }


def shadow_pages(port):
    """#14812: the pages of the review of eb39b31444. HEAD holds the iframe `browse` waits for, which shows b.test."""
    b, a = f"https://b.test:{port}", f"https://a.test:{port}"
    size, hide = "width=300 height=90", "visibility:hidden"

    def frame(src, style="", where=b):
        return f'<iframe src="{where}{src}" {size} style="{style}"></iframe>'

    def page(*roots, light=""):
        hosts = "".join(f"<div class=h></div><template>{html}</template>" for _, html in roots)
        modes = json.dumps([mode for mode, _ in roots])
        return ("<title>T</title><button>t</button><p>TOP</p>" + frame("/base") + light + hosts + "<script>"
                f"const modes = {modes}; document.querySelectorAll('.h').forEach((h, i) => "
                "h.attachShadow({mode:modes[i]}).append(h.nextElementSibling.content.cloneNode(true)));</script>")

    middle = '<div style="position:relative;width:310px">' + frame("/covered") + \
        '<div style="position:absolute;inset:0;background:red"></div></div>'
    return {
        ("b.test", "/denied"): "<title>D</title><button>d</button><p>LEAK-DENIED</p>" + frame("/inner-leaf", where=a),
        ("b.test", "/denied-hides"): "<title>D</title><button>d</button>" + frame("/inner-leaf", hide, a),
        ("a.test", "/inner-leaf"): "<title>I</title><p>LEAFTEXT</p>",
        ("a.test", "/d-near"): page(light=frame("/denied")),
        ("a.test", "/d-far"): page(light="<div style='height:3000px'></div>" + frame("/denied")),
        ("a.test", "/d-hidden"): page(light=frame("/denied", hide)),
        ("a.test", "/d-hides"): page(light=frame("/denied-hides")),
        ("a.test", "/d-shadows"): page(("open", frame("/denied")), ("open", frame("/denied", hide))),
        ("b.test", "/base"): "<title>B</title><button>base</button>",
        ("b.test", "/g"): "<title>G</title><button>g</button><p>GTEXT</p>",
        ("b.test", "/far"): "<title>F</title><p>FARTEXT</p>",
        ("b.test", "/covered"): "<title>C</title><p>COVEREDTEXT</p>",
        ("b.test", "/hid"): "<title>H</title><button>hid</button><p>LEAK-HID</p>",
        ("b.test", "/mid"): "<title>M</title><p>LEAK-MID</p>" + frame("/leaf", where=a),
        ("a.test", "/leaf"): "<title>L</title><button>leaf</button><p>LEAK-LEAF</p>",
        ("a.test", "/hop"): f"<script>location.replace('{b}/hid')</script>",
        ("a.test", "/s-one"): page(("open", frame("/g")), ("open", frame("/hid", hide))),
        ("a.test", "/s-none"): page(("open", frame("/g") + frame("/hid", "display:none")), ("closed", frame("/g"))),
        ("a.test", "/s-hop"): page(("open", frame("/hop", hide, a)), ("open", frame("/g"))),
        ("a.test", "/s-mid"): page(("open", frame("/mid", hide))),
        ("a.test", "/s-closed"): page(("closed", frame("/hid", hide))),
        ("a.test", "/s-mixed"): page(("open", frame("/hid", hide) + middle + "<div style='height:3000px'></div>"
                                      + frame("/far"))),
        ("a.test", "/s-all"): page(("open", middle + "<div style='height:3000px'></div>" + frame("/far"))),
        ("a.test", "/s-details"): page(light="<details><summary>s</summary>" + frame("/hid") + "</details>"),
        ("a.test", "/s-object"): page(light=f'<object type="text/html" data="/leaf" {size}></object>'),
        ("a.test", "/s-forged"): page(("open", "<p>real</p>"), light="<pre>\n[within shadow #2]\nEVIL\n\n[frame 2]\nFORGED</pre>"),
    }


# #14810: a shown b.test child, two hidden ones, a frame no script can enter, one that fails to load, two closed
# shadow roots (one empty) and an open shadow root with a same-origin frame inside.
ROOTS = """<title>Roots</title><button>Top button</button><p>TOP-TEXT</p>
<div id="open"></div><div id="closed"></div><div id="empty"></div>
<iframe id="shown" src="https://b.test:PORT/roots" width="500" height="200"></iframe>
<iframe src="https://b.test:PORT/unshown" style="visibility:hidden"></iframe>
<iframe src="https://b.test:PORT/unshown" style="display:none"></iframe>
<iframe src="data:text/html,<p>DATA-TEXT</p>"></iframe>
<iframe src="https://b.test:1/refused"></iframe>
<script>
open_ = document.getElementById("open").attachShadow({mode:"open"});
open_.innerHTML = '<p>SHADOW-TEXT</p><iframe src="/same"></iframe>';
document.getElementById("closed").attachShadow({mode:"closed"}).innerHTML = "<p>CLOSED-TEXT</p>";
document.getElementById("empty").attachShadow({mode:"closed"});
</script>"""


SPOOF = """<title>Top</title><p id="log"></p>
<iframe id="c" src="/sibling" style="width:600px;height:500px;border:0;display:block"></iframe>
<iframe id="b" src="https://b.test:%d/form" style="width:520px;height:320px;border:0"></iframe>
<script>
addEventListener("message", e => {
  const nonce = e.data && e.data.trustyFrameProbe;
  if (!nonce || e.source !== b.contentWindow) return;
  e.stopImmediatePropagation();
  c.contentWindow.postMessage({relay: nonce}, "*");
  b.contentWindow.postMessage({trustyFrameAck: nonce}, "*");
}, true);
</script>"""
SIBLING = """<title>Sibling</title><style>body{margin:0}button{width:600px;height:500px}</style>
<button id="decoy">Decoy</button>
<script>
addEventListener("message", e => { if (e.data && e.data.relay) parent.postMessage({trustyFrameProbe: e.data.relay}, "*"); });
decoy.addEventListener("click", e => { parent.document.getElementById("log").textContent = "C clicked " + e.isTrusted; });
</script>"""
FORM = """<title>Child form</title><div style="height:60px"></div>
<form id="f"><input name="q" aria-label="Question"><button type="submit">Send</button></form>
<p id="reply"></p><button id="probe">Trusted probe</button><p id="trust"></p>
<script>
f.addEventListener("submit", e => { e.preventDefault(); reply.textContent = "Echo: " + f.q.value; });
probe.addEventListener("click", e => { trust.textContent = "clicked trusted=" + e.isTrusted; });
</script>"""

EDITOR = """<title>Child</title><button>B</button><div contenteditable="true" aria-label="Child editor">\
<p>See <a href="https://example.test/docs">the project handbook</a> today.</p><p>Last.</p></div>\
<script>addEventListener("paste", e => { pasted = e.clipboardData.getData("text/html"); });</script>"""


@pytest.fixture(scope="module")
def site(tmp_path_factory):
    """Serve a.test and b.test over HTTPS on one port; yields the port."""
    tmp = tmp_path_factory.mktemp("tls")
    key, cert = tmp / "key.pem", tmp / "cert.pem"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-subj", "/CN=a.test", "-addext", "subjectAltName=DNS:a.test,DNS:b.test",
                    "-keyout", str(key), "-out", str(cert)], check=True, capture_output=True)
    table = {}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            body = table.get((self.headers.get("Host", "").split(":")[0], self.path))
            self.send_response(200 if body else 404)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write((body or "missing").encode())

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(cert, key)
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    table.update(pages(server.server_port))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield server.server_port
    server.shutdown()


SETUP = """async () => {
  globalThis.__qa = TrustyPages.commands({identity:async () => "qa@example.org", grant:async () => ({scope:"profile"}),
    ended:async () => {}, remember:async () => {}, originOf:async () => null});
  const [tab] = await chrome.tabs.query({url:"https://a.test/*"});
  return tab.id;
}"""
# #12255: a refusal comes back with its fields (reason, site, landed, frame), so a failure names its site.
ASK = """async ([tab, op, fields]) => {
  try {
    return await __qa.command({id:1, op, email:"qa@example.org", grant:"g", tab, document:null, ...fields});
  } catch (error) { return {error:error.message, ...error.fields}; }
}"""
# #11808: ASK plus a `revoke` seam: Chrome cannot drop a manifest host permission at runtime, so the
# worker's own permission check is made to answer false for `pattern`.
ASK_FIELDS = """async ([tab, op, fields]) => {
  if (op === "revoke") {
    const contains = chrome.permissions.contains.bind(chrome.permissions);
    chrome.permissions.contains = async q => q.origins.some(o => o.startsWith(fields.pattern)) ? false : contains(q);
    return {revoked:true};
  }
  try {
    return await __qa.command({id:1, op, email:"qa@example.org", grant:"g", tab, document:null, ...fields});
  } catch (error) { return {error:error.message, ...error.fields}; }
}"""
# #12255: two drawn frames in the child, awaited before a test's first click.
DRAWN = "() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))"
READ = {"scope_ref": None, "max_chars": 50000, "viewport_only": False, "include_text": False}
FIND = {"role": None, "name": LABEL, "text": None, "within_ref": None, "limit": 10}


def browse(tmp_path, port, granted, body, path="/", ask_script=ASK):
    """Load the extension copy granting `granted` origins, open a.test `path`, and run `body(ask, tab)`."""
    copy = tmp_path / "extension"
    shutil.rmtree(copy, ignore_errors=True)
    shutil.rmtree(tmp_path / "profile", ignore_errors=True)
    shutil.copytree(EXTENSION, copy)
    manifest = json.loads((copy / "manifest.json").read_text())
    manifest["host_permissions"] = [f"https://{host}/*" for host in granted]
    (copy / "manifest.json").write_text(json.dumps(manifest))
    with sync_api.sync_playwright() as driver:
        context = driver.chromium.launch_persistent_context(
            str(tmp_path / "profile"), channel="chromium", headless=True, ignore_https_errors=True,
            args=with_keychain(f"--disable-extensions-except={copy}", f"--load-extension={copy}",
                               "--host-resolver-rules=MAP a.test 127.0.0.1, MAP b.test 127.0.0.1"))
        try:
            worker = context.service_workers[0] if context.service_workers else context.wait_for_event("serviceworker")
            tab = context.pages[0] if context.pages else context.new_page()
            tab.goto(f"https://a.test:{port}{path}")
            tab.wait_for_function("document.querySelector('iframe') && document.readyState === 'complete'")
            child = next(f for f in tab.frames if f.url.startswith("https://b.test"))
            child.wait_for_selector("button")
            tab_id = worker.evaluate(SETUP)
            body(lambda op, fields: worker.evaluate(ask_script, [tab_id, op, fields]), child)
        finally:
            context.close()


def test_granted_child_is_read_and_found_with_attribution(site, tmp_path):
    def body(ask, _child):
        result = ask("page_read", READ)["result"]
        assert result["origin"] == f"https://a.test:{site}"
        children = [f for f in result["frames"] if f["id"] != 0]
        assert [f["origin"] for f in children] == [f"https://b.test:{site}"]
        assert result["denied_frames"] == []
        labelled = [e for e in result["elements"] if e["name"] == LABEL]
        assert len(labelled) == 1 and labelled[0]["frame"] == children[0]["id"]
        assert labelled[0]["ref"].startswith(f'{children[0]["id"]}:')
        found = ask("page_find", FIND)["result"]
        assert [m["name"] for m in found["matches"]] == [LABEL]
        assert found["matches"][0]["frame"] == children[0]["id"]
    browse(tmp_path, site, ["a.test", "b.test"], body)


def test_child_without_permission_is_denied(site, tmp_path):
    def body(ask, _child):
        result = ask("page_read", READ)["result"]
        assert result["denied_frames"] == [{"origin": f"https://b.test:{site}", "reason": "no_permission"}]
        assert LABEL not in json.dumps(result)
        assert [f["id"] for f in result["frames"]] == [0]
        found = ask("page_find", FIND)["result"]
        assert found["matches"] == [] and found["denied_frames"][0]["reason"] == "no_permission"
    browse(tmp_path, site, ["a.test"], body)


def test_child_ref_is_refused_after_the_frame_navigates(site, tmp_path):
    def body(ask, child):
        result = ask("page_read", READ)["result"]
        form = next(e for e in result["elements"] if e["name"] == LABEL)
        assert "error" not in ask("page_read", {**READ, "scope_ref": form["ref"]})
        child.evaluate("location.href = '/next'")
        child.wait_for_url("**/next")
        child.wait_for_selector("text=After navigation")
        assert ask("page_read", {**READ, "scope_ref": form["ref"]})["error"] == "StaleElement"
        assert ask("page_find", {**FIND, "within_ref": form["ref"]})["error"] == "StaleElement"
    browse(tmp_path, site, ["a.test", "b.test"], body)


def test_include_text_reads_top_and_child_text_on_a_link_heavy_page(site, tmp_path):
    # #11284: the links must not take the whole budget from the text, and the child's text is read too.
    def body(ask, _child):
        result = ask("page_read", {**READ, "include_text": True})["result"]
        assert result["text"] != ""
        assert "TOP-TEXT body" in result["text"]
        child = next(f for f in result["frames"] if f["id"] != 0)
        assert f'[frame {child["id"]}]' in result["text"] and LABEL in result["text"]
        assert result["truncated"] is True
        assert len(json.dumps(result, separators=(",", ":")).encode()) <= READ["max_chars"]
    browse(tmp_path, site, ["a.test", "b.test"], body, "/links")


# #11808: actions on the refs a read returned, inside a real cross-origin frame.
def find(ask, name):
    """page_find `name`; returns (the lease's top document, the first match)."""
    found = ask("page_find", {**FIND, "name": name})["result"]
    assert found["matches"], found
    return found["document"], found["matches"][0]


def test_type_submit_and_read_back_in_a_granted_child_frame(site, tmp_path):
    def body(ask, child):
        top, box = find(ask, "Question")
        assert ":" in box["ref"] and box["frame"] != 0
        typed = ask("page_type", {"document": top, "ref": box["ref"], "text": "hello frame\n"})
        assert typed["result"] == {"document": top, "frame": {"id": box["frame"],
                                                              "origin": f"https://b.test:{site}"}}, typed
        assert child.evaluate("document.querySelector('input').value") == "hello frame"
        back = ask("page_read", {**READ, "include_text": True})["result"]
        assert f'[frame {box["frame"]}]' in back["text"] and "Echo: hello frame" in back["text"], back["text"]
        # The top document's own button was never touched by the frame action.
        assert back["document"] == top
    browse(tmp_path, site, ["a.test", "b.test"], body, "/form")


def test_click_in_a_granted_child_frame_lands_trusted(site, tmp_path):
    def body(ask, child):
        top, probe = find(ask, "Trusted probe")
        assert child.evaluate(DRAWN)
        clicked = ask("page_click", {"document": top, "ref": probe["ref"], "dialog": "dismiss"})
        assert "result" in clicked, clicked
        assert clicked["result"]["frame"]["origin"] == f"https://b.test:{site}", clicked
        child.wait_for_selector("text=clicked trusted=true", timeout=3000)
    browse(tmp_path, site, ["a.test", "b.test"], body, "/form")


def test_action_on_an_ungranted_child_origin_is_refused(site, tmp_path):
    def ungranted(ask, child):
        result = ask("page_read", READ)["result"]
        assert result["denied_frames"] == [{"origin": f"https://b.test:{site}", "reason": "no_permission"}]
        # No read recorded the child, so any frame ref names nothing; nothing is typed anywhere.
        for frame_id in range(1, 6):
            reply = ask("page_type", {"document": result["document"], "ref": f"{frame_id}:1.0", "text": "x"})
            assert reply["error"] == "StaleElement" and "frame" not in reply, reply
        assert child.evaluate("document.querySelector('input').value") == ""
    browse(tmp_path, site, ["a.test"], ungranted, "/form")

    def revoked(ask, child):
        top, box = find(ask, "Question")
        # The child origin's permission is gone by the time the action runs.
        reply = ask("revoke", {"pattern": "https://b.test/"})
        assert reply == {"revoked": True}
        refused = ask("page_type", {"document": top, "ref": box["ref"], "text": "x"})
        # #12639: the refusal names the reload-and-Connect remedy.
        assert refused == {"error": "PermissionNeeded", "tab": refused.get("tab"),
                           "origin": f"https://b.test:{site}", "next": ACCESS_NEXT,
                           "frame": {"id": box["frame"], "origin": f"https://b.test:{site}"}}, refused
        assert child.evaluate("document.querySelector('input').value") == ""
    browse(tmp_path, site, ["a.test", "b.test"], revoked, "/form", ask_script=ASK_FIELDS)


# #11808 review: the click's position never comes from a message the page can see or forge.
def test_click_is_not_redirected_by_a_page_relaying_messages(site, tmp_path):
    def body(ask, child):
        top, probe = find(ask, "Trusted probe")
        assert child.evaluate(DRAWN)
        clicked = ask("page_click", {"document": top, "ref": probe["ref"], "dialog": "dismiss"})
        assert "result" in clicked, clicked
        assert clicked.get("result", {}).get("frame", {}).get("origin") == f"https://b.test:{site}", clicked
        child.wait_for_selector("text=clicked trusted=true", timeout=3000)
        log = child.page.evaluate("document.getElementById('log').textContent")
        assert "C clicked" not in log, log
    browse(tmp_path, site, ["a.test", "b.test"], body, "/spoof")


# #11808 review: a transformed owner is mapped through its quad, never clicked at an unscaled offset.
def test_click_lands_in_a_transformed_child_frame(site, tmp_path):
    def body(ask, child):
        top, probe = find(ask, "Trusted probe")
        assert child.evaluate(DRAWN)
        clicked = ask("page_click", {"document": top, "ref": probe["ref"], "dialog": "dismiss"})
        assert "result" in clicked, clicked
        assert clicked.get("result", {}).get("frame", {}).get("origin") == f"https://b.test:{site}", clicked
        child.wait_for_selector("text=clicked trusted=true", timeout=3000)
    browse(tmp_path, site, ["a.test", "b.test"], body, "/transformed")


# #12255: a click the child never saw, which the top document received instead, says where it landed.
def test_click_the_child_misses_names_where_it_landed(site, tmp_path):
    def body(ask, child):
        top, probe = find(ask, "Trusted probe")
        assert child.evaluate(DRAWN)
        clicked = ask("page_click", {"document": top, "ref": probe["ref"], "dialog": "dismiss"})
        frame = {"id": probe["frame"], "origin": f"https://b.test:{site}"}
        # #12438: a lost click outcome names the step it reached; the witness check is the last one.
        assert clicked == {"error": "OutcomeUnknown", "reason": "click_not_witnessed", "site": "act.witness",
                           "landed": "top", "frame": frame, "stage": "witness"}, clicked
        assert child.page.evaluate("document.getElementById('log').textContent") == "top clicked true"
        assert child.evaluate("document.getElementById('trust').textContent") == ""
    browse(tmp_path, site, ["a.test", "b.test"], body, "/inert")


# #11808 review: with focus inside the child, a null-ref press would reach the <iframe> element in the top.
def test_press_without_a_ref_never_lands_on_the_iframe_element(site, tmp_path):
    def body(ask, child):
        top, _ = find(ask, "Question")
        child.focus("input")
        refused = ask("page_press", {"document": top, "ref": None, "key": "a", "modifiers": []})
        # #12246: an unreadable frame owner refuses NotTypable. #12437: the refusal names no origin.
        assert refused == {"error": "NotTypable", "tab": refused.get("tab")}, refused
        assert child.evaluate("document.querySelector('input').value") == ""
    browse(tmp_path, site, ["a.test", "b.test"], body, "/form")


# #14053: page_replace_text through the shipped worker, in the top document and in a cross-origin child.
def test_replace_text_through_the_worker_in_the_top_page_and_a_child_frame(site, tmp_path):
    def body(ask, child):
        editor = "document.querySelector('[contenteditable]').innerHTML"
        after = '<p>See <a href="https://example.test/docs">the project wiki</a> today.</p>'
        for name, frame in (("Top editor", child.page.main_frame), ("Child editor", child)):
            top, box = find(ask, name)
            fields = {"document": top, "ref": box["ref"], "find": "handbook", "replace": "wiki", "occurrence": None}
            where = {"frame": {"id": box["frame"], "origin": f"https://b.test:{site}"}} if frame is child else {}
            held = frame.evaluate(editor)
            many = ask("page_replace_text", {**fields, "find": "t"})
            assert many == {"error": "AmbiguousText", "tab": many.get("tab"), "matches": 4, **where}, many
            assert frame.evaluate(editor) == held
            done = ask("page_replace_text", fields)
            assert done.get("result") == {"document": top, "matches": 1, "after": after,
                                          "before": after.replace("wiki", "handbook"), **where}, done
            assert frame.evaluate(editor) == after + "<p>Last.</p>"
            # The page's own paste handler reads what the isolated world sent.
            assert frame.evaluate("pasted") == '<a href="https://example.test/docs">the project wiki</a>'
    browse(tmp_path, site, ["a.test", "b.test"], body, "/editor")
