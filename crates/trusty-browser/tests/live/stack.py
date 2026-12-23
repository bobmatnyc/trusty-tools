"""The real trusty-browser parts connected end to end, in one private directory (#14053).

Why: the Rust smoke test fakes the extension worker, and the Chromium tests fake the grant and have no broker.
Neither shows that a tool call over MCP changes a page.
What: [`Stack`] runs `trusty-browser-mcp` (stdio), `trusty-browser serve`, the native host that Chromium launches,
the extension in Chromium, and pages on loopback. A test uses `serve` for a page, `open` for a leased tab
and `call` for a tool.

Real: both binaries and all four sockets, the stdio MCP transport, Chromium's native messaging, the pairing and
proof handshake, the popup's Connect click, and the extension the broker itself published, which must equal this
checkout's extension/ byte for byte.

Fake:
- Key store: in memory (the broker's test mode), so the login Keychain is not used.
- Enrollment peer check: open (the same test mode); the real one admits only Chrome from /Applications.
- Native-host registration: written here into the temporary profile, because a test build refuses `install-host`.
  The launchers have the real `exec` line, without the missing-binary guard line.
- The extension copy's patches: PATCHES and `patch_manifest`, each with its reason.
- The popup is opened as a tab, since headless Chromium has no toolbar to click.
- DNS: every name but 127.0.0.1 and localhost fails to resolve.

Extension point for #14102: `serve(pages, host="localhost")` beside the default 127.0.0.1 gives two origins, each
[`Site`] records every request with its headers, and a second `open` gives a second leased tab.
Test: test_replace_text_live.py.
"""

import contextlib
import json
import os
import queue
import shutil
import signal
import socket
import socketserver
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from unittest import mock

from sandbox import BANNER, Processes, Refused, Sandbox, bounded, check, chromium, until

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "extension"))
from chromium_args import with_keychain  # noqa: E402  (#12446: every launch carries the keychain flags)

EXTENSION = Path(__file__).resolve().parents[2] / "extension"
ORIGIN = "chrome-extension://jabfhcolknbbdajilgpficniedhcfahc"  # src/peer_darwin.rs ORIGIN
EMAIL = "harness@example.org"
LOOPBACK = ["http://127.0.0.1/*", "http://localhost/*"]
RESOLVER = "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1, EXCLUDE localhost"

# (file, exact text that must occur once, replacement, reason). HOST is this run's own native-host name.
PATCHES = [
    ("worker.js", 'chrome.identity.getProfileUserInfo({accountStatus:"ANY"})', '({email:"%s"})' % EMAIL,
     "a new profile has no signed-in account"),
    ("worker.js", 'connectNative("com.trusty.browser")', 'connectNative("HOST")',
     "the installed name must be unreachable, whichever directory Chromium looks in"),
    ("worker.js", 'connectNative("com.trusty.browser.enroll")', 'connectNative("HOST.enroll")',
     "the same, for the enrollment host"),
]


def patch_manifest(manifest):
    """Grant loopback at install and ask for nothing else: headless Chromium cannot answer the permission prompt
    of the Connect click, and the run must hold no access to https sites."""
    return {**manifest, "host_permissions": LOOPBACK, "optional_host_permissions": LOOPBACK}


def copy_extension(published, target, host_name):
    """Copy the extension the broker published and patch the copy; refuse one that is not this checkout's."""
    def files(top):
        return {p.relative_to(top): p.read_bytes() for p in top.rglob("*") if p.is_file() and p.name != ".DS_Store"}
    if not published.is_dir():
        raise Refused("the broker published no extension")
    ours, theirs = files(EXTENSION), files(published)
    name = Path("manifest.json")
    manifest = json.loads(theirs.get(name, b"{}"))
    # The broker adds only its stamp. The copy keeps it, so the worker sees the build it expects and never reloads.
    bare = {k: v for k, v in manifest.items() if k != "version_name"}
    differ = sorted(str(p) for p in ours.keys() | theirs.keys() if p != name and ours.get(p) != theirs.get(p))
    if differ or bare != json.loads(ours[name]):
        raise Refused(f"the broker embeds another extension than this checkout's; rebuild it ({differ or [str(name)]})")
    shutil.copytree(published, target)
    (target / name).write_text(json.dumps(patch_manifest(manifest)))
    for file, old, new, reason in PATCHES:
        text = (target / file).read_text(encoding="utf-8")
        if text.count(old) != 1:
            raise Refused(f"{file} holds {old!r} {text.count(old)} times, not once; update the patch ({reason})")
        (target / file).write_text(text.replace(old, new.replace("HOST", host_name)), encoding="utf-8")


def register_hosts(box):
    """The two launchers and manifests of src/install_host.rs, under this run's host name and profile."""
    for suffix, sock in (("", "service.sock"), (".enroll", "enrollment.sock")):
        launcher = box.state / f"chrome-native-host{suffix}"
        launcher.write_text(f'#!/bin/sh\nexec {box.browser_bin} native-host --socket {box.state / sock} "$@"\n')
        launcher.chmod(0o700)
        name = box.host_name + suffix
        (box.hosts / f"{name}.json").write_text(json.dumps({
            "name": name, "description": "Trusty Browser live test host", "type": "stdio", "path": str(launcher),
            "allowed_origins": [ORIGIN + "/"]}))


class Site(socketserver.ThreadingTCPServer):
    """A loopback web server that serves `pages` ({path: HTML bytes}) and records each request it gets."""

    daemon_threads = True  # allow_reuse_address stays False: a port another service listens on is never shared.

    def __init__(self, pages, host):
        if host not in ("127.0.0.1", "localhost"):
            raise Refused(f"{host} is not a loopback name this harness serves")
        self.pages, self.requests = pages, []
        super().__init__(("127.0.0.1", 0), Handler)
        port = self.server_address[1]
        # `localhost` may resolve to ::1 first, where another service could hold the same port number.
        with contextlib.suppress(OSError):
            socket.create_connection(("::1", port), timeout=0.5).close()
            self.server_close()
            raise Refused(f"port {port} on ::1 belongs to a running service")
        self.origin = f"http://{host}:{port}"
        threading.Thread(target=self.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True).start()

    def close(self):
        self.shutdown()
        self.server_close()


class Handler(BaseHTTPRequestHandler):
    timeout = 10

    def answer(self):
        self.server.requests.append({"method": self.command, "path": self.path, "headers": self.headers.items()})
        body = self.server.pages.get(self.path.partition("?")[0])
        self.send_response(404 if body is None else 200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body or b"")))
        self.end_headers()
        self.wfile.write(body or b"")

    do_GET = do_POST = do_OPTIONS = answer

    def log_message(self, *_):
        pass


class Mcp:
    """`trusty-browser-mcp` over its real transport: one JSON-RPC message per line on stdio."""

    def __init__(self, box, log):
        self.proc = subprocess.Popen([str(box.mcp_bin), "--state", str(box.state)], stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=log, env=box.environment(), cwd=box.root)
        self.lines, self.last = queue.Queue(), 0
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.proc.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def send(self, message):
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", **message}).encode() + b"\n")
        self.proc.stdin.flush()

    def request(self, method, params, seconds=40):  # longer than the server's own 30 s wait for the broker
        self.last += 1
        self.send({"id": self.last, "method": method, "params": params})
        try:
            line = self.lines.get(timeout=seconds)
        except queue.Empty:
            raise TimeoutError(f"waited {seconds} s for the MCP reply to {method} {params}") from None
        if line is None:
            raise RuntimeError(f"trusty-browser-mcp closed its output before answering {method} {params}")
        reply = json.loads(line)
        assert reply.get("id") == self.last and "result" in reply, reply
        return reply["result"]

    def close(self):
        self.proc.stdin.close()
        self.proc.wait(timeout=10)


class Tab:
    """A page in Chromium (`page`), its Chrome tab id (`tab`) and the MCP session's `lease` on it."""

    def __init__(self, stack, page, tab, lease):
        self.stack, self.page, self.tab, self.lease = stack, page, tab, lease

    def call(self, tool, **args):
        return self.stack.call(tool, lease=self.lease, **args)

    def ref(self, name):
        """The ref page_read gives the one element called `name`."""
        failed, read = self.call("page_read")
        assert not failed, read
        [found] = [e["ref"] for e in read["elements"] if e["name"] == name]
        return found

    def close(self):
        failed, reply = self.call("browser_release")
        self.page.close()
        assert not failed, reply


class Stack:
    """Every part, running and connected inside `with Stack() as stack:`; ended and removed after it."""

    def __init__(self):
        self.box = self.processes = self.broker = self.driver = self.context = self.mcp = None
        self.sites, self.opened, self.handlers = [], 0, {}

    def __enter__(self):
        # A terminated run cleans up as an interrupted one does.
        for sign in (signal.SIGTERM, signal.SIGHUP):
            self.handlers[sign] = signal.signal(sign, signal.default_int_handler)
        try:
            self._start()
        except BaseException as error:
            for note in self._logs():  # read before the directory goes
                error.add_note(note)
            try:
                self._stop()
            except Exception as cleanup:  # the first error is the one to report
                error.add_note(f"cleanup: {cleanup}")
            raise
        return self

    def __exit__(self, *_):
        self._stop()

    def _start(self):
        if sys.platform != "darwin":
            raise Refused("pairing through the native host works on macOS only (src/peer_darwin.rs)")
        browser = chromium()
        self.box = box = Sandbox()
        box.install_binaries()
        for name, digest in box.hashes.items():
            print(f"live harness: {name} sha256 {digest}")  # pytest shows it on a failure, or with -rP
        env = box.broker_environment()
        check(box, env, browser)
        self.processes = Processes(box, browser)
        self._start_broker(env)
        copy_extension(box.state / "extension", box.extension, box.host_name)
        register_hosts(box)
        self._start_browser(browser)
        self._connect_popup()
        with open(box.logs / "mcp.log", "wb") as log:
            self.mcp = Mcp(box, log)
        hello = {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "live", "version": "0"}}
        assert self.mcp.request("initialize", hello)["serverInfo"]["name"] == "trusty-browser"
        self.mcp.send({"method": "notifications/initialized"})
        failed, attached = self.call("browser_connect")
        assert not failed and attached["email"] == EMAIL, attached

    def _start_broker(self, env):
        box, path = self.box, self.box.logs / "broker.log"
        # The argv the native host requires of the broker (src/peer_darwin.rs `service_argv_ok`).
        with open(path, "wb") as log:
            self.broker = subprocess.Popen([str(box.browser_bin), "--state", str(box.state), "serve"], env=env,
                                           stdin=subprocess.DEVNULL, stdout=log, stderr=log, cwd=box.root)

        def exited():
            return self.broker.poll() is not None and f"it exited with {self.broker.returncode}"
        # The banner comes before the broker opens anything, and no pairing happens until it was seen.
        until("the broker's test-mode banner", 20, lambda: BANNER in path.read_text(errors="replace"), exited)
        until("the broker's four sockets", 20, lambda: all(s.is_socket() for s in box.sockets()), exited)

    def _start_browser(self, browser):
        from playwright.sync_api import sync_playwright

        box = self.box
        # Playwright hands its driver this process's environment, so the driver starts under the allowlist too.
        with mock.patch.dict(os.environ, box.environment(), clear=True), bounded("the Playwright driver", 30):
            self.driver = sync_playwright().start()
        with bounded("Chromium to start", 60):
            self.context = self.driver.chromium.launch_persistent_context(
                str(box.profile), executable_path=str(browser), headless=True, env=box.environment(),
                args=with_keychain(f"--disable-extensions-except={box.extension}", f"--load-extension={box.extension}",
                                   "--no-proxy-server", RESOLVER))
        self.context.set_default_timeout(20_000)
        with bounded("the extension's service worker", 30):
            workers = self.context.service_workers or [self.context.wait_for_event("serviceworker")]
        assert [w.url for w in workers] == [ORIGIN + "/worker.js"], workers

    def _connect_popup(self):
        """Click Connect: the worker pairs over the enrollment host, then proves its key on the service host."""
        page = self.context.new_page()
        with bounded("the popup to show Connected", 60):
            page.goto(ORIGIN + "/setup.html")
            try:
                page.locator("#connect").click()
                page.locator("#disconnect").wait_for(state="visible", timeout=30_000)
            except Exception as error:
                with contextlib.suppress(Exception):  # the popup may be what failed
                    error.add_note(f"popup status: {page.locator('#status').inner_text(timeout=2000)!r}")
                raise
        page.close()

    def serve(self, pages, host="127.0.0.1"):
        """A new recording [`Site`] for `pages`, reached as http://`host`:<its own port>."""
        self.sites.append(Site(pages, host))
        return self.sites[-1]

    def open(self, url):
        """Open `url` in a new tab and lease that tab over MCP."""
        page = self.context.new_page()
        page.goto(url)
        # Two tabs may share an origin; the title tells which Chrome tab id is this page's.
        self.opened += 1
        title = f"live tab {self.opened}"
        page.evaluate("title => { document.title = title; }", title)
        failed, listed = self.call("browser_tabs")
        assert not failed, listed
        [tab] = [t["tab"] for t in listed["tabs"] if t["title"] == title]
        failed, selected = self.call("browser_select", tab=tab)
        assert not failed and selected["access"] is True, selected
        return Tab(self, page, tab, selected["lease"])

    def call(self, tool, **args):
        """(failed, reply) of one MCP tool call; a refusal's reply is the broker's JSON."""
        result = self.mcp.request("tools/call", {"name": tool, "arguments": args})
        if not result["isError"]:
            return False, result["structuredContent"]
        text, prefix = result["content"][0]["text"], f"Error executing tool {tool}: "
        assert text.startswith(prefix + "{"), text
        return True, json.loads(text.removeprefix(prefix))

    def _logs(self):
        if self.box:
            for path in sorted(self.box.logs.glob("*.log")):
                yield f"{path.name}: {path.read_text(errors='replace')[-2000:]}"

    def _stop(self):
        errors = []

        def attempt(what, seconds, step):
            try:
                with bounded(what, seconds):
                    step()
            except Exception as error:  # one failed step must not keep the later ones from running
                errors.append(f"{what}: {error}")

        try:
            if self.processes:
                attempt("the process list", 15, self.processes.note)
            if self.mcp:
                attempt("trusty-browser-mcp to exit", 15, self.mcp.close)
            if self.context:
                attempt("Chromium to close", 20, self.context.close)
            if self.driver:
                attempt("the Playwright driver to stop", 15, self.driver.stop)
            if self.broker:
                self.broker.terminate()
                attempt("the broker to exit", 15, self.broker.wait)
            for site in self.sites:
                attempt("a page server to stop", 5, site.close)
        finally:
            try:
                if self.processes:
                    forced = self.processes.end()
                    errors += [f"had to be ended by a signal: {command[:200]}" for command in forced]
            finally:
                # After the processes: nothing of this run still writes here.
                if self.box:
                    self.box.remove()
                for sign, handler in self.handlers.items():
                    signal.signal(sign, handler)
        if errors:
            raise RuntimeError("cleanup finished with errors: " + "; ".join(errors))
