"""Secret-field typing in the real unpacked extension, with no stubbed extension API (#12246, #12437).

Why: a stubbed `chrome.runtime.getFrameId` once hid that Chrome has no such API, and page_type_at refused every
field in the real browser. These checks run the shipped worker code against real Chromium frames.
What: one HTTPS server answers a.test (the top page, with a same-origin iframe, a cross-origin b.test iframe
and an <object> holding a b.test document) and b.test; Chromium maps both names to 127.0.0.1 and loads a copy
of the shipped extension whose manifest only adds `host_permissions` for both origins. [`probe`] reports the
extension APIs the typing path calls, by `typeof` and a real call; [`checks`] drives page_tab,
page_screenshot and page_type_at through TrustyPages.commands in the service worker, as the native port would,
and reads each field back; [`ref_checks`] finds a b.test password field on /refs by name and types into it by its
frame ref with page_type, with no typing grant (#12437). Only the worker's own deps (identity, grant table) are
filled in.
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_secret_fields_live.py
Test: `test_the_typing_path_extension_apis_exist`, `test_page_type_at_types_only_in_readable_frames`,
`test_a_typing_op_carrying_secret_origins_is_invalid`,
`test_a_frame_ref_into_a_cross_origin_secret_field_types_with_no_grant`,
`test_the_protected_autocomplete_tokens_are_treated_alike` (#14496).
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
        # #14496: one field per protected autocomplete token, and two plain ones.
        ("a.test", "/tokens"): """<title>Tokens</title>
<input aria-label="number" autocomplete="section-x billing CC-Number" value="held-number">
<input aria-label="csc" autocomplete="cc-csc" value="held-csc">
<input aria-label="exp" type="month" autocomplete="cc-exp" value="2031-04">
<select aria-label="month" autocomplete="cc-exp-month"><option>m-01<option selected>m-04<option>m-07</select>
<select aria-label="year" autocomplete="cc-exp-year"><option>y-30<option selected>y-31</select>
<div aria-label="editor" contenteditable="true" autocomplete="cc-number">held-editor</div>
<input aria-label="holder" autocomplete="cc-name" value="plain-holder">
<select aria-label="brand" autocomplete="cc-type"><option>b-1<option selected>b-2</select>
<p>Marker m-04 stays</p>""",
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
            args=with_keychain(f"--disable-extensions-except={extension_copy}", f"--load-extension={extension_copy}",
                               "--host-resolver-rules=MAP a.test 127.0.0.1, MAP b.test 127.0.0.1"))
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
    cases = [
        ("top plain", "top", "#top-user"),
        ("same-origin child plain", "same", "#user"),
        ("top secret", "top", "#top-pw"),
        ("same-origin child secret", "same", "#pw"),
        ("cross-origin child plain", "cross", "#user"),
        ("cross-origin child secret", "cross", "#pw"),
        ("object holding a cross-origin document", "obj", "#user"),
        # #12246: a click on a label's text focuses its control, so the text lands in the control.
        ("top label text, plain", "top", "#top-label", "#top-name"),
    ]
    out = {}
    for name, which, selector, *read in cases:
        frame = frame_of(page, port, which)
        box = frame.locator(selector).bounding_box()
        selector = read[0] if read else selector
        metrics = ask("page_screenshot", {"document": document})["result"]["metrics"]
        fields = {"document": document, "x": box["x"] + box["width"] / 2, "y": box["y"] + box["height"] / 2,
                  "metrics": metrics, "dialog": "dismiss", "text": "typed"}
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
    typed = lambda reply: reply.get("ok") is True and reply["result"] == {"document": reply["result"]["document"]}  # noqa: E731
    # #12437: a secret field types like a plain one, with no grant.
    for name in ["top plain", "same-origin child plain", "top secret", "same-origin child secret",
                 "top label text, plain"]:
        reply, value = got[name]
        assert typed(reply) and value == "typed", (name, reply, value)
    for name in ["cross-origin child plain", "cross-origin child secret", "object holding a cross-origin document"]:
        reply, value = got[name]
        assert reply.get("error") == "NotTypable" and "origin" not in reply, (name, reply)
        assert value == "", (name, value)


# #12246: typing by ref runs pageKeys in the ref's own document (docs/activation-codes.md, "Ref versus focus").
FIND = {"role": None, "text": None, "within_ref": None, "limit": 10}
VALUES = """() => Object.fromEntries([...document.querySelectorAll("input")].map(el => [el.id, el.value]))"""


def ref_checks(worker, tab, page, port):
    """Type by the child password field's frame ref, first with a stray `secret_origins` key, then with none.

    Returns {"match", "document", "refused", "typed"}; each reply is paired with every field's value after it.
    """
    ask = lambda op, fields: worker.evaluate(ASK, [tab, op, fields])  # noqa: E731
    found = ask("page_find", {**FIND, "document": None, "name": "Child password"})
    assert "result" in found, found
    cross = frame_of(page, port, "cross")
    values = lambda: {"top": page.main_frame.evaluate(VALUES), "child": cross.evaluate(VALUES)}  # noqa: E731
    match = next(m for m in found["result"]["matches"] if m["frame"] != 0)
    document = found["result"]["document"]
    typing = {"document": document, "ref": match["ref"], "text": "typed"}
    # #12437: `secret_origins` is no longer a command key.
    refused = ask("page_type", {**typing, "secret_origins": [f"https://b.test:{port}"]})
    after_refused = values()
    typed = ask("page_type", typing)
    return {"match": match, "document": document, "refused": (refused, after_refused), "typed": (typed, values())}


@pytest.fixture(scope="module")
def by_ref(site, tmp_path_factory):
    """One browser session over /refs, shared by the two ref cases."""
    tmp = tmp_path_factory.mktemp("refs")
    return session(tmp / "profile", tmp / "extension", site,
                   lambda worker, tab, page: ref_checks(worker, tab, page, site), path="/refs")


EMPTY = {"top": {"top-user": "", "top-pw": ""}, "child": {"user": "", "pw": ""}}


def test_a_typing_op_carrying_secret_origins_is_invalid(by_ref):
    match = by_ref["match"]
    assert ":" in match["ref"], match
    reply, values = by_ref["refused"]
    assert reply.get("error") == "InvalidRequest", reply
    assert values == EMPTY, values


def test_a_frame_ref_into_a_cross_origin_secret_field_types_with_no_grant(by_ref, site):
    child = f"https://b.test:{site}"
    match = by_ref["match"]
    reply, values = by_ref["typed"]
    assert reply.get("ok") is True, reply
    assert reply["result"] == {"document": by_ref["document"], "frame": {"id": match["frame"], "origin": child}}, reply
    assert values == {"top": EMPTY["top"], "child": {"user": "", "pw": "typed"}}, values


def token_checks(worker, tab):
    """Read, find, type, select and replace on /tokens; returns every reply by name."""
    ask = lambda op, fields: worker.evaluate(ASK, [tab, op, fields])  # noqa: E731
    read = ask("page_read", {"document": None, "scope_ref": None, "max_chars": 50000, "viewport_only": False,
                             "include_text": True})
    entries = {e["name"]: e for e in read["result"]["elements"]}
    at = lambda name: {"document": read["result"]["document"], "ref": entries[name]["ref"]}  # noqa: E731
    return {
        "read": read["result"], "entries": entries,
        "find": ask("page_find", {**FIND, "document": None, "name": "held-"})["result"]["matches"],
        "number": ask("page_type", {**at("number"), "text": "typed"})["result"],
        "exp": ask("page_type", {**at("exp"), "text": "2032-05"})["result"],
        "month": [ask("page_select", {**at("month"), "value": v})["result"] for v in ["m-04", "m-07"]],
        "brand": ask("page_select", {**at("brand"), "value": "b-1"})["result"],
        "editor": ask("page_replace_text", {**at("editor"), "find": "held", "replace": "x", "occurrence": None}),
    }


def test_the_protected_autocomplete_tokens_are_treated_alike(site, tmp_path):
    def body(worker, tab, page):
        got = token_checks(worker, tab)
        got["after"] = page.evaluate("() => [...document.querySelectorAll('input,select')].map(el => el.value)")
        return got

    got = session(tmp_path / "profile", tmp_path / "extension", site, body, path="/tokens")
    entries, document = got["entries"], got["read"]["document"]
    for name in ["number", "csc", "exp", "month", "year"]:
        assert "value" not in entries[name], entries[name]
        assert not any("selected" in o for o in entries[name].get("options", [])), entries[name]
    assert [o["value"] for o in entries["month"]["options"]] == ["m-01", "m-04", "m-07"]
    assert "held-" not in json.dumps(got["read"]) and got["find"] == []
    assert "Marker m-04 stays" in got["read"]["text"]
    assert entries["holder"]["value"] == "plain-holder" and entries["brand"]["value"] == "b-2"
    assert got["number"] == {"document": document}
    assert got["exp"] == {"document": document, "value": None}
    assert got["month"] == [{"document": document, "value": None}] * 2
    assert got["brand"] == {"document": document, "changed": True, "value": "b-1"}
    assert got["editor"].get("error") == "NotTypable", got["editor"]
    assert got["after"] == ["typed", "held-csc", "2032-05", "m-07", "y-31", "plain-holder", "b-1"]
