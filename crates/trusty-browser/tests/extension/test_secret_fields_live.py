"""Secret-field typing in the real unpacked extension, with no stubbed extension API (#12246).

Why: a stubbed `chrome.runtime.getFrameId` once hid that Chrome has no such API, and page_type_at refused every
field in the real browser. These checks run the shipped worker code against real Chromium frames.
What: one HTTPS server answers a.test (the top page, with a same-origin iframe, a cross-origin b.test iframe
and an <object> holding a b.test document) and b.test; Chromium maps both names to 127.0.0.1 and loads a copy
of the shipped extension whose manifest only adds `host_permissions` for both origins. [`probe`] reports the
extension APIs the typing path calls, by `typeof` and a real call; [`checks`] drives page_tab,
page_screenshot and page_type_at through TrustyPages.commands in the service worker, as the native port would,
and reads each field back; [`ref_checks`] finds a b.test password field on /refs by name and types into it by its
frame ref with page_type. Only the worker's own deps (identity, grant table) are filled in.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_secret_fields_live.py
Test: `test_the_typing_path_extension_apis_exist`, `test_page_type_at_types_only_in_readable_frames`,
`test_a_frame_ref_into_a_cross_origin_secret_field_names_the_child_origin`,
`test_a_frame_ref_under_an_exact_grant_types_only_into_its_field`.
"""

import json
import shutil
import ssl
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

sync_api = pytest.importorskip("playwright.sync_api")

EXTENSION = Path(__file__).resolve().parents[2] / "extension"
BOX = "position:absolute;left:{x}px;top:{y}px;width:360px;height:110px;border:0"


def pages(port):
    child = f"https://b.test:{port}"
    return {
        ("a.test", "/"): f"""<title>Top</title><style>body{{margin:0}} input{{position:absolute;width:200px}}</style>
<input id="top-user" style="left:20px;top:20px">
<input id="top-pw" type="password" style="left:20px;top:60px">
<label id="top-label" for="top-name" style="position:absolute;left:480px;top:20px">Name</label>
<input id="top-name" style="left:480px;top:60px">
<div id="closed"></div>
<iframe id="same" src="/same" style="{BOX.format(x=20, y=120)}"></iframe>
<iframe id="cross" src="{child}/field" style="{BOX.format(x=20, y=260)}"></iframe>
<object id="obj" type="text/html" data="{child}/field" style="{BOX.format(x=20, y=400)}"></object>
<script>document.getElementById("closed").attachShadow({{mode:"closed"}}).innerHTML = "<input>";</script>""",
        ("a.test", "/same"): FIELDS,
        ("b.test", "/field"): FIELDS,
        # #12246: the ref cases; each field has a name page_find can match, so the test types by ref.
        ("a.test", "/refs"): f"""<title>Refs</title><style>body{{margin:0}} input{{position:absolute;width:200px}}</style>
<input id="top-user" aria-label="Top user" style="left:20px;top:20px">
<input id="top-pw" type="password" aria-label="Top password" style="left:20px;top:60px">
<iframe id="cross" src="{child}/login" style="{BOX.format(x=20, y=120)}"></iframe>""",
        ("b.test", "/login"): """<title>Login</title><style>body{margin:0} input{position:absolute;left:10px;width:200px}</style>
<input id="user" aria-label="Child user" style="top:10px">
<input id="pw" type="password" aria-label="Child password" style="top:50px">""",
    }


FIELDS = """<title>Fields</title><style>body{margin:0} input{position:absolute;left:10px;width:200px}</style>
<input id="user" style="top:10px"><input id="pw" type="password" style="top:50px">"""


@pytest.fixture(scope="module")
def site(tmp_path_factory):
    """Serve a.test and b.test over HTTPS on one port; yields the port."""
    tmp = tmp_path_factory.mktemp("tls")
    yield from serve(tmp)


def serve(tmp):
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
    try:
        yield server.server_port
    finally:
        server.shutdown()


SETUP = """async () => {
  globalThis.__qa = TrustyPages.commands({identity:async () => "qa@example.org", grant:async () => ({scope:"profile"}),
    ended:async () => {}, remember:async () => {}, originOf:async () => null});
  const [tab] = await chrome.tabs.query({url:"https://a.test/*"});
  return tab.id;
}"""
ASK = """async ([tab, op, fields]) => {
  try {
    return await __qa.command({id:1, op, email:"qa@example.org", grant:"g", tab, ...fields});
  } catch (error) { return {error:error.message, ...error.fields}; }
}"""
# Each typing-path API by typeof and one real call; the injected half runs in the tab's isolated world.
PROBE = """async tab => {
  const out = {};
  const kind = (name, value) => { out[name] = {typeof:typeof value}; return out[name]; };
  const run = async (name, call) => { try { out[name].call = await call(); } catch (error) { out[name].call = "threw: " + error.message; } };
  kind("chrome.runtime.getFrameId (worker)", chrome.runtime.getFrameId);
  kind("chrome.scripting.executeScript", chrome.scripting.executeScript);
  const [top] = await chrome.scripting.executeScript({target:{tabId:tab, frameIds:[0]}, func:() => location.origin});
  await run("chrome.scripting.executeScript", async () => ({frameIds0:{frameId:top.frameId,
    documentId:typeof top.documentId, result:top.result}}));
  kind("executeScript documentIds", chrome.scripting.executeScript);
  await run("executeScript documentIds", async () => {
    const [hit] = await chrome.scripting.executeScript({target:{tabId:tab, documentIds:[top.documentId]},
      func:() => ({getFrameId:typeof chrome.runtime?.getFrameId, openOrClosedShadowRoot:typeof chrome.dom?.openOrClosedShadowRoot,
        closedRoot:!!chrome.dom?.openOrClosedShadowRoot?.(document.getElementById("closed"))})});
    return {frameId:hit.frameId, sameDocument:hit.documentId === top.documentId, result:hit.result};
  });
  kind("executeScript allFrames", chrome.scripting.executeScript);
  await run("executeScript allFrames", async () => (await chrome.scripting.executeScript({target:{tabId:tab, allFrames:true},
    func:() => location.origin})).map(h => ({frameId:h.frameId, documentId:typeof h.documentId, result:h.result})));
  kind("chrome.tabs.getZoom", chrome.tabs.getZoom);
  await run("chrome.tabs.getZoom", () => chrome.tabs.getZoom(tab));
  kind("chrome.debugger.attach", chrome.debugger.attach);
  kind("chrome.debugger.onEvent.addListener", chrome.debugger.onEvent?.addListener);
  kind("chrome.debugger.sendCommand Input.insertText", chrome.debugger.sendCommand);
  await run("chrome.debugger.sendCommand Input.insertText", async () => {
    await chrome.debugger.attach({tabId:tab}, "1.3");
    try { return await chrome.debugger.sendCommand({tabId:tab}, "Input.insertText", {text:""}); }
    finally { await chrome.debugger.detach({tabId:tab}); }
  });
  kind("chrome.permissions.contains", chrome.permissions.contains);
  await run("chrome.permissions.contains", () => chrome.permissions.contains({origins:["https://b.test/*"]}));
  return out;
}"""


def session(profile, extension_copy, port, body, path="/"):
    """Load the extension copy, open a.test `path`, and run `body(worker, tab_id, page)`."""
    shutil.rmtree(extension_copy, ignore_errors=True)
    shutil.rmtree(profile, ignore_errors=True)
    shutil.copytree(EXTENSION, extension_copy)
    manifest = json.loads((extension_copy / "manifest.json").read_text())
    manifest["host_permissions"] = ["https://a.test/*", "https://b.test/*"]
    (extension_copy / "manifest.json").write_text(json.dumps(manifest))
    with sync_api.sync_playwright() as driver:
        context = driver.chromium.launch_persistent_context(
            str(profile), channel="chromium", headless=True, ignore_https_errors=True,
            viewport={"width": 800, "height": 600},
            args=[f"--disable-extensions-except={extension_copy}", f"--load-extension={extension_copy}",
                  "--host-resolver-rules=MAP a.test 127.0.0.1, MAP b.test 127.0.0.1"])
        try:
            worker = context.service_workers[0] if context.service_workers else context.wait_for_event("serviceworker")
            page = context.pages[0] if context.pages else context.new_page()
            page.goto(f"https://a.test:{port}{path}")
            page.wait_for_function("document.readyState === 'complete'")
            for frame in page.frames:
                frame.wait_for_selector("input", state="attached")
            return body(worker, worker.evaluate(SETUP), page)
        finally:
            context.close()


def frame_of(page, port, which):
    if which == "top":
        return page.main_frame
    owned = [f for f in page.frames if f.parent_frame is page.main_frame]
    return next(f for f in owned if f.frame_element().get_attribute("id") == which)


def checks(worker, tab, page, port):
    """Run the live cases; returns {case: (reply, field value after)}."""
    ask = lambda op, fields: worker.evaluate(ASK, [tab, op, fields])  # noqa: E731
    document = ask("page_tab", {})["result"]["document"]
    top, child = f"https://a.test:{port}", f"https://b.test:{port}"
    cases = [
        ("top plain", "top", "#top-user", None),
        ("same-origin child plain", "same", "#user", None),
        ("top secret", "top", "#top-pw", None),
        ("same-origin child secret", "same", "#pw", None),
        ("same-origin child secret, granted", "same", "#pw", [top]),
        ("cross-origin child plain", "cross", "#user", None),
        ("cross-origin child secret, granted", "cross", "#pw", [child]),
        ("object holding a cross-origin document", "obj", "#user", [child]),
        # #12246: a click on a label's text focuses its control, so the text lands in the control.
        ("top label text, plain", "top", "#top-label", None, "#top-name"),
    ]
    out = {}
    for name, which, selector, granted, *read in cases:
        frame = frame_of(page, port, which)
        box = frame.locator(selector).bounding_box()
        selector = read[0] if read else selector
        metrics = ask("page_screenshot", {"document": document})["result"]["metrics"]
        fields = {"document": document, "x": box["x"] + box["width"] / 2, "y": box["y"] + box["height"] / 2,
                  "metrics": metrics, "dialog": "dismiss", "text": "typed"}
        if granted:
            fields["secret_origins"] = granted
        reply = ask("page_type_at", fields)
        value = frame.eval_on_selector(selector, "el => el.value")
        frame.eval_on_selector(selector, "el => { el.value = ''; }")
        out[name] = (reply, value)
    return out


def test_the_typing_path_extension_apis_exist(site, tmp_path):
    got = session(tmp_path / "profile", tmp_path / "extension", site,
                  lambda worker, tab, _page: worker.evaluate(PROBE, tab))
    assert got["chrome.runtime.getFrameId (worker)"]["typeof"] == "undefined", got
    for name, entry in got.items():
        if name != "chrome.runtime.getFrameId (worker)":
            assert entry["typeof"] == "function", (name, entry)
            assert not str(entry.get("call", "")).startswith("threw"), (name, entry)
    injected = got["executeScript documentIds"]["call"]["result"]
    assert injected == {"getFrameId": "undefined", "openOrClosedShadowRoot": "function", "closedRoot": True}, injected
    assert {h["frameId"] for h in got["executeScript allFrames"]["call"]} >= {0}


def test_page_type_at_types_only_in_readable_frames(site, tmp_path):
    got = session(tmp_path / "profile", tmp_path / "extension", site,
                  lambda worker, tab, page: checks(worker, tab, page, site))
    top = f"https://a.test:{site}"
    typed = lambda reply: reply.get("ok") is True and reply["result"] == {"document": reply["result"]["document"]}  # noqa: E731
    for name in ["top plain", "same-origin child plain", "same-origin child secret, granted",
                 "top label text, plain"]:
        reply, value = got[name]
        assert typed(reply) and value == "typed", (name, reply, value)
    for name in ["top secret", "same-origin child secret"]:
        reply, value = got[name]
        assert {k: reply.get(k) for k in ["error", "origin"]} == {"error": "NotTypable", "origin": top}, (name, reply)
        assert value == "", (name, value)
    for name in ["cross-origin child plain", "cross-origin child secret, granted",
                 "object holding a cross-origin document"]:
        reply, value = got[name]
        assert {k: reply.get(k) for k in ["error", "origin"]} == {"error": "NotTypable", "origin": None}, (name, reply)
        assert value == "", (name, value)


# #12246: typing by ref runs pageKeys in the ref's own document, so a frame ref is classified against the
#   child's origin, not the top's (docs/activation-codes.md, "Ref versus focus").
FIND = {"role": None, "text": None, "within_ref": None, "limit": 10}
VALUES = """() => Object.fromEntries([...document.querySelectorAll("input")].map(el => [el.id, el.value]))"""


def ref_checks(worker, tab, page, port):
    """Type by the child password field's frame ref, under a top-only grant and then under the child's own.

    Returns {"match", "document", "refused", "typed"}; each reply is paired with every field's value after it.
    """
    ask = lambda op, fields: worker.evaluate(ASK, [tab, op, fields])  # noqa: E731
    top, child = f"https://a.test:{port}", f"https://b.test:{port}"
    found = ask("page_find", {**FIND, "document": None, "name": "Child password"})
    assert "result" in found, found
    cross = frame_of(page, port, "cross")
    values = lambda: {"top": page.main_frame.evaluate(VALUES), "child": cross.evaluate(VALUES)}  # noqa: E731
    match = next(m for m in found["result"]["matches"] if m["frame"] != 0)
    document = found["result"]["document"]
    typing = {"document": document, "ref": match["ref"], "text": "typed"}
    refused = ask("page_type", {**typing, "secret_origins": [top]})
    after_refused = values()
    typed = ask("page_type", {**typing, "secret_origins": [child]})
    return {"match": match, "document": document, "refused": (refused, after_refused), "typed": (typed, values())}


@pytest.fixture(scope="module")
def by_ref(site, tmp_path_factory):
    """One browser session over /refs, shared by the two ref cases."""
    tmp = tmp_path_factory.mktemp("refs")
    return session(tmp / "profile", tmp / "extension", site,
                   lambda worker, tab, page: ref_checks(worker, tab, page, site), path="/refs")


EMPTY = {"top": {"top-user": "", "top-pw": ""}, "child": {"user": "", "pw": ""}}


def test_a_frame_ref_into_a_cross_origin_secret_field_names_the_child_origin(by_ref, site):
    child = f"https://b.test:{site}"
    match = by_ref["match"]
    assert ":" in match["ref"], match
    reply, values = by_ref["refused"]
    # A grant for the top origin does not cover the child's field; the refusal names the child's origin.
    assert {k: reply.get(k) for k in ["error", "origin", "frame"]} == {
        "error": "NotTypable", "origin": child, "frame": {"id": match["frame"], "origin": child}}, reply
    assert values == EMPTY, values


def test_a_frame_ref_under_an_exact_grant_types_only_into_its_field(by_ref, site):
    child = f"https://b.test:{site}"
    match = by_ref["match"]
    reply, values = by_ref["typed"]
    assert reply.get("ok") is True, reply
    assert reply["result"] == {"document": by_ref["document"], "frame": {"id": match["frame"], "origin": child}}, reply
    assert values == {"top": EMPTY["top"], "child": {"user": "", "pw": "typed"}}, values
