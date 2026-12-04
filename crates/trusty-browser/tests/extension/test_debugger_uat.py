"""Real-Chromium UAT for a refused debugger attach on page_click (#12244).

Why: the unit tests fake chrome.debugger, so its error texts are guesses there; this
proves against real Chromium which attach failures page_click recovers from and which
it names. A sign-in page (the Google account chooser of #12244) is where a password
manager shows its own frame, and Chrome refuses any extension's debugger on such a page.
What: one HTTP server answers a page with a button. Chromium loads a copy of the shipped
extension and a second, unrelated extension (no key, so a different id) whose setup.html
is web-accessible. The commands run in the extension's service worker through
TrustyPages.commands, as the native port would drive them.
#12446: on that page the refused trusted click falls back to a page-script click (isTrusted false).
Run: python3 -m pytest crates/trusty-browser/tests/extension/test_debugger_uat.py
Test: `test_a_leftover_attachment_of_ours_is_freed_and_the_click_lands`,
`test_another_extensions_frame_refuses_then_the_script_click_lands`.
"""

import json
import shutil
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

# #12446: every launch carries the keychain flags.
from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

EXTENSION = Path(__file__).resolve().parents[2] / "extension"
SETUP = """async () => {
  globalThis.__qa = TrustyPages.commands({identity:async () => "qa@example.org", grant:async () => ({scope:"profile"}),
    ended:async () => {}, remember:async () => {}, originOf:async () => null});
  const [tab] = await chrome.tabs.query({url:"http://127.0.0.1/*"});
  return tab.id;
}"""
ASK = """async ([tab, op, fields]) => {
  if (op === "leave_attached") { await chrome.debugger.attach({tabId:tab}, "1.3"); return {left:true}; }
  // #12446: page_emulate takes no document.
  const base = op === "page_emulate" ? {} : {document:null};
  try {
    return await __qa.command({id:1, op, email:"qa@example.org", grant:"g", tab, ...base, ...fields});
  } catch (error) { return __qa.failure({id:1, op}, error); }
}"""
FIND = {"role": None, "name": "Go", "text": None, "within_ref": None, "limit": 10}


@pytest.fixture(scope="module")
def site():
    """Serve `/` (a button, plus an iframe when `frame` is set); yields (port, table)."""
    table = {}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            frame = f'<iframe src="{table["frame"]}"></iframe>' if table.get("frame") else ""
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(f"<title>Sign in</title><button>Go</button>{frame}".encode())

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield server.server_port, table
    server.shutdown()


def browse(tmp_path, port, table, body, frame=False):
    """Load ours and an unrelated extension, open the page, and run `body(ask)`."""
    ours, other = tmp_path / "ours", tmp_path / "other"
    for copy in (ours, other):
        shutil.rmtree(copy, ignore_errors=True)
        shutil.copytree(EXTENSION, copy)
        manifest = json.loads((copy / "manifest.json").read_text())
        manifest["host_permissions"] = ["http://127.0.0.1/*"]
        if copy == other:
            manifest.pop("key")
            manifest["name"] = "Unrelated"
            manifest["web_accessible_resources"] = [{"resources": ["setup.html"], "matches": ["<all_urls>"]}]
        (copy / "manifest.json").write_text(json.dumps(manifest))
    shutil.rmtree(tmp_path / "profile", ignore_errors=True)
    with sync_api.sync_playwright() as driver:
        context = driver.chromium.launch_persistent_context(
            str(tmp_path / "profile"), channel="chromium", headless=True,
            args=with_keychain(f"--disable-extensions-except={ours},{other}", f"--load-extension={ours},{other}"))
        try:
            while len(context.service_workers) < 2:
                context.wait_for_event("serviceworker")
            workers = {w.evaluate("chrome.runtime.getManifest().name"): w for w in context.service_workers}
            worker = workers["Trusty Browser"]
            other_id = workers["Unrelated"].url.split("/")[2]
            table["frame"] = f"chrome-extension://{other_id}/setup.html" if frame else None
            tab = context.pages[0] if context.pages else context.new_page()
            tab.goto(f"http://127.0.0.1:{port}/")
            if frame:
                tab.wait_for_function("document.querySelector('iframe')")
                tab.wait_for_timeout(500)
            tab_id = worker.evaluate(SETUP)
            body(lambda op, fields: worker.evaluate(ASK, [tab_id, op, fields]), tab)
        finally:
            context.close()


def click(ask):
    found = ask("page_find", FIND)["result"]
    assert found["matches"], found
    return ask("page_click", {"document": found["document"], "ref": found["matches"][0]["ref"], "dialog": "dismiss"})


def test_a_leftover_attachment_of_ours_is_freed_and_the_click_lands(site, tmp_path):
    port, table = site

    def body(ask, tab):
        tab.evaluate("() => { document.querySelector('button').onclick = e => { document.title = 'clicked ' + e.isTrusted; }; }")
        assert ask("leave_attached", {}) == {"left": True}
        clicked = click(ask)
        assert "result" in clicked, clicked
        assert clicked["result"]["path"] == "trusted", clicked  # #12446
        tab.wait_for_function("document.title === 'clicked true'", timeout=3000)
    browse(tmp_path, port, table, body)


def test_another_extensions_frame_refuses_then_the_script_click_lands(site, tmp_path):
    """#12446: Chrome refuses the debugger and names the frame's holder; the click then lands as a script click."""
    port, table = site

    def body(ask, tab):
        refused = ask("page_emulate", {"javascript": True, "color_scheme": "dark", "width": 0, "height": 0})
        assert refused["error"] == "DebuggerBusy", refused
        assert refused["holder"] == "extension-frame", refused
        assert refused["cause"] == "Cannot access a chrome-extension:// URL of different extension", refused
        assert "password manager" in refused["next"], refused
        tab.evaluate("() => { document.querySelector('button').onclick = e => { document.title = 'clicked ' + e.isTrusted; }; }")
        clicked = click(ask)
        assert clicked.get("result", {}).get("path") == "script", clicked
        assert clicked["result"]["holder"] == "extension-frame", clicked
        tab.wait_for_function("document.title === 'clicked false'", timeout=3000)
        # page_click_at takes the same fallback at a viewport point.
        tab.evaluate("() => { document.title = 'Sign in'; }")
        at = tab.evaluate("""() => { const r = document.querySelector('button').getBoundingClientRect();
          return {x: r.left + r.width / 2, y: r.top + r.height / 2, metrics: {css_width: innerWidth,
            css_height: innerHeight, device_pixel_ratio: devicePixelRatio, zoom: 1, scroll_x: scrollX,
            scroll_y: scrollY}}; }""")
        top = ask("page_find", FIND)["result"]["document"]
        pointed = ask("page_click_at", {"document": top, "dialog": "dismiss", **at})
        assert pointed.get("result", {}).get("path") == "script", pointed
        tab.wait_for_function("document.title === 'clicked false'", timeout=3000)
    browse(tmp_path, port, table, body, frame=True)
