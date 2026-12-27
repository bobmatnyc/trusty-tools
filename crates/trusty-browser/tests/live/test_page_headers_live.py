"""page_headers over MCP, from a vault value to the requests of a real Chromium (#14102, live acceptance).

Why: the extension's own tests fake the broker and the vault, and the Rust tests fake the browser. Neither shows that
a value goes from the vault to one origin of one tab and nowhere else.
What: [`VaultStack`] (vault.py, stack.py: what is real and what is fake) and recording servers on 127.0.0.1 and
localhost, which are different hosts to Chromium. The value is invented. Every case first shows the header in force
in the tab, and an absence is only read from a request the server did receive. The settings list the one origin a case
sends the value to (`list_only`); every other origin is unlisted. One case changes what Chrome does:
`test_the_alarm_removes_rules_that_apply_late` keeps one call back (vault.py KEEP_NEXT_SET).
Opt-in: skipped, also in CI, unless TRUSTY_BROWSER_LIVE_BIN_DIR is set; then it fails, never skips, when a
prerequisite is missing. Run on macOS, from the repository root. The binaries may come from another checkout, whose extension/ must equal this one's:
  cargo build -p trusty-browser -p trusty-secrets --bins --features test-seams
  TRUSTY_BROWSER_LIVE_BIN_DIR=<the build's output directory> \\
    python3 -m pytest -q -rP crates/trusty-browser/tests/live/test_page_headers_live.py
Watch the desktop as test_replace_text_live.py describes; no dialog should appear.
Test: `TestOneConnection`, `test_the_end_of_the_session_ends_the_headers`,
`test_the_end_of_the_grant_ends_the_headers`, `test_a_worker_restart_ends_the_headers`,
`test_the_alarm_removes_rules_that_apply_late`, `test_an_origin_with_a_long_host_name_is_accepted`.
"""

import json
import secrets
import time
from pathlib import Path

import pytest

from sandbox import until
from stack import LIVE_ONLY, Hidden, Reply
from vault import ALARM, HAS_LATE_SET, HELD, KEEP_NEXT_SET, LATE_SET, RULES, VaultStack, holding

pytestmark = LIVE_ONLY

NAME, KEY, MISSING = "X-Live-Visitor", "LIVE_VISITOR", "LIVE_MISSING"  # no word that the captures redact by name
VALUE = Hidden(f"invented visitor {secrets.token_hex(4)}")
LITERAL = Hidden(f"invented literal {secrets.token_hex(4)}")
REFERENCE = f"secret://{KEY}"
FETCH = "url => fetch(url, {mode: 'no-cors', cache: 'no-store'}).then(() => null)"
XHR = """url => new Promise((done, fail) => {
  const ask = new XMLHttpRequest(); ask.open('GET', url); ask.onload = () => done(null); ask.onerror = fail; ask.send();
})"""
# A dedicated worker of the page, and what it runs: one fetch after the other, then "" or the first error.
ASK_WORKER = """urls => new Promise((done, fail) => {
  const worker = new Worker('/worker.js');
  worker.onerror = () => fail(new Error('the dedicated worker did not run'));
  worker.onmessage = ({data}) => { worker.terminate(); done(data); };
  worker.postMessage(urls);
})"""
WORKER = b"""onmessage = async ({data}) => {
  try {
    for (const url of data) await fetch(url, {mode: 'no-cors', cache: 'no-store'});
    postMessage('');
  } catch (error) { postMessage(String(error)); }
};"""


def html(body="ready"):
    return Reply(200, {"Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store"}, body.encode())


def pages(**more):
    """A site's pages. Nothing is cached, so each load asks for every part again."""
    script = Reply(200, {"Content-Type": "text/javascript", "Cache-Control": "no-store"}, b"0;")
    return {"/": html(), "/page": html("<script src='/app.js'></script><img src='/image'>ready"), "/app.js": script,
            **{f"/{name}": html() for name in ("fetch", "xhr", "control", "image", "landed", "inner-fetch")},
            **{f"/{name}": page for name, page in more.items()}}


def carried(requests):
    """The values of the header in each request; a request without it gives an empty list."""
    return [[value for name, value in r["headers"] if name.lower() == NAME.lower()] for r in requests]


def shown(requests):
    """The names of the headers that hold the value, in any of the requests."""
    return [name for r in requests for name, value in r["headers"] if VALUE in value]


def set_headers(tab, site, reference=REFERENCE, name=NAME):
    return tab.call("page_headers", origin=site.origin, headers=[{"name": name, "value_ref": reference}])


def list_only(stack, site):
    """List `site` alone. The missing key is listed too, so that its refusal is about the key, not the site."""
    stack.list_sites({KEY: [site.origin], MISSING: [site.origin]})


def in_force(tab, site):
    """Load `/control` of `site` in the tab: whether that request carried the header."""
    before = len([r for r in site.requests if r["path"] == "/control"])
    tab.page.goto(site.origin + "/control")
    values = carried(site.wait("/control", before + 1))[-1]
    assert values in ([], [VALUE]), values
    return values == [VALUE]


def start(stack, site):
    """A new tab on `site` with the headers in force there and nowhere before."""
    no_rules(stack)  # a tab closed just before may still have its own
    tab = stack.open(site.origin + "/")
    assert not in_force(tab, site)
    list_only(stack, site)
    failed, reply = set_headers(tab, site)
    assert not failed, reply
    assert (reply["ok"], reply["tab"], reply["origin"], reply["headers"]) == (True, tab.tab, site.origin, [NAME])
    assert in_force(tab, site)
    return tab


def no_rules(stack):
    until("the header rules to go", 15, lambda: stack.rules() == 0)


def running():
    """A connected stack whose files, logs and MCP output are searched for the values at its end."""
    with VaultStack({KEY: VALUE}, unsaid=[LITERAL]) as stack:
        yield stack
        assert stack.leaks() == []


# One stack at a time: Playwright allows one driver. A class-scoped stack ends before the first `fresh` one starts.
shared = pytest.fixture(scope="class", name="stack")(running)
fresh = pytest.fixture(name="fresh")(running)


class TestOneConnection:
    """Cases that leave the browser, its grant and the MCP session connected."""

    @pytest.fixture(autouse=True)
    def closed_tabs(self, stack):
        """A failed case must not leave its tab, and the headers on it, to the next one."""
        before = list(stack.context.pages)
        yield
        for page in stack.context.pages:
            if page not in before:
                page.close()

    @pytest.fixture
    def target(self, stack):
        return stack.serve(pages())

    @pytest.fixture
    def other(self, stack):
        return stack.serve(pages(), host="localhost")

    def test_every_request_of_the_tab_to_the_origin_carries_it(self, stack, target):
        tab = start(stack, target)
        failed, reply = tab.call("page_navigate", url=target.origin + "/page")
        assert not failed, reply
        parts = ("/page", "/app.js", "/image")
        assert {p: carried(target.wait(p)) for p in parts} == {p: [[VALUE]] for p in parts}
        tab.page.wait_for_load_state()
        tab.page.evaluate(FETCH, "/fetch")
        tab.page.evaluate(XHR, "/xhr")
        assert carried(target.wait("/fetch") + target.wait("/xhr")) == [[VALUE], [VALUE]]
        failed, reply = tab.call("page_reload")
        assert not failed, reply
        assert {p: carried(target.wait(p, 2)) for p in parts} == {p: [[VALUE], [VALUE]] for p in parts}
        tab.close()

    def test_another_tab_of_the_same_origin_does_not(self, stack, target):
        tab, second = start(stack, target), stack.open(target.origin + "/page")
        second.page.evaluate(FETCH, "/fetch")
        assert carried(target.wait("/page") + target.wait("/app.js") + target.wait("/fetch")) == [[], [], []]
        assert in_force(tab, target)
        assert not in_force(second, target)
        second.close()
        tab.close()

    def test_another_origin_in_the_same_tab_does_not(self, stack, target, other):
        tab = start(stack, target)
        tab.page.evaluate(FETCH, other.origin + "/fetch")
        tab.page.goto(other.origin + "/page")
        assert carried(other.wait("/fetch") + other.wait("/page") + other.wait("/app.js")) == [[], [], []]
        assert in_force(tab, target)
        tab.close()

    def test_a_redirect_to_another_origin_does_not_take_it_along(self, stack, target, other):
        target.pages["/away"] = Reply(302, {"Location": other.origin + "/landed", "Cache-Control": "no-store"})
        tab = start(stack, target)
        tab.page.evaluate(FETCH, "/away")
        tab.page.goto(target.origin + "/away")
        assert carried(target.wait("/away", 2)) == [[VALUE], [VALUE]]
        assert carried(other.wait("/landed", 2)) == [[], []]
        assert in_force(tab, target)
        tab.close()

    def test_a_dedicated_worker_carries_it_to_the_origin_only(self, stack, target, other):
        """The worker's script and its fetches are requests of the tab; the ones to the other origin show that the
        origin decides, also after a redirect."""
        target.pages["/worker.js"] = target.pages["/app.js"]._replace(body=WORKER)
        target.pages["/away"] = Reply(302, {"Location": other.origin + "/landed", "Cache-Control": "no-store"})
        tab = start(stack, target)
        asked = [target.origin + "/fetch", other.origin + "/fetch", target.origin + "/away", target.origin + "/xhr"]
        assert tab.page.evaluate(ASK_WORKER, asked) == ""
        parts = ("/worker.js", "/fetch", "/away", "/xhr")
        assert {p: carried(target.wait(p)) for p in parts} == {p: [[VALUE]] for p in parts}
        assert {p: carried(other.wait(p)) for p in ("/fetch", "/landed")} == {"/fetch": [[]], "/landed": [[]]}
        assert not shown(other.requests)
        assert in_force(tab, target)
        tab.close()

    def test_a_foreign_frame_in_the_page_does_not(self, stack, target, other):
        target.pages["/outer"] = html(f"<iframe src='{other.origin}/framed'></iframe>")
        other.pages["/framed"] = html(f"<script>({FETCH})('{target.origin}/fetch')</script>")
        tab = start(stack, target)
        tab.page.goto(target.origin + "/outer")
        assert carried(target.wait("/outer")) == [[VALUE]]
        assert carried(other.wait("/framed") + target.wait("/fetch")) == [[], []]
        assert in_force(tab, target)
        tab.close()

    def test_a_frame_of_the_origin_in_a_foreign_page_does_not(self, stack, target, other):
        other.pages["/outer"] = html(f"<iframe src='{target.origin}/inner'></iframe>")
        target.pages["/inner"] = html(f"<script>({FETCH})('/inner-fetch')</script>")
        tab = start(stack, target)
        tab.page.goto(other.origin + "/outer")
        assert carried(target.wait("/inner") + target.wait("/inner-fetch")) == [[], []]
        assert in_force(tab, target)
        tab.close()

    def test_a_clear_ends_it(self, stack, target):
        tab = start(stack, target)
        failed, reply = tab.call("page_headers", origin=None, headers=[])
        assert not failed and reply["headers"] == [], reply
        assert not in_force(tab, target)
        assert stack.rules() == 0
        tab.close()

    def test_closing_the_tab_ends_it(self, stack, target):
        tab, second = start(stack, target), stack.open(target.origin + "/")
        assert stack.rules() == 2
        tab.page.close()  # without a release or a clear before it
        no_rules(stack)
        assert not in_force(second, target)
        second.close()

    def test_another_session_takes_the_tab_without_the_headers(self, stack, target):
        tab, b = start(stack, target), stack.attach()
        failed, reply = tab.call("browser_release")
        assert not failed, reply
        assert in_force(tab, target)  # so it is the takeover that ends them, not the release
        failed, taken = b.call("browser_select", tab=tab.tab)
        assert not failed and taken["access"] is True, taken
        assert "headers_cleared" not in taken, taken
        assert stack.rules() == 0
        failed, reply = b.call("page_navigate", lease=taken["lease"], url=target.origin + "/page")
        assert not failed, reply
        tab.page.wait_for_load_state()
        tab.page.evaluate(FETCH, "/fetch")
        parts = ("/page", "/app.js", "/image", "/fetch")
        assert {p: carried(target.wait(p)) for p in parts} == {p: [[]] for p in parts}
        failed, told = stack.call("browser_tabs")
        assert not failed and told.get("headers_cleared") == [{"tab": tab.tab, "origin": target.origin}], told
        failed, again = stack.call("browser_tabs")
        assert not failed and "headers_cleared" not in again, again  # told once
        b.close()

    @pytest.mark.parametrize("reference, error, reason", [
        (LITERAL, "InvalidRequest", "not_a_vault_reference"),
        (f"secret://{MISSING}", "SecretRefused", "key_not_found"),
    ], ids=["literal", "missing"])
    def test_a_refused_value_sends_no_header(self, stack, target, reference, error, reason):
        no_rules(stack)
        tab = stack.open(target.origin + "/")
        list_only(stack, target)
        failed, reply = set_headers(tab, target, reference)
        assert failed, reply
        assert (reply["error"], reply.get("field"), reply.get("reason")) == (error, "headers", reason)
        assert stack.rules() == 0
        tab.page.goto(target.origin + "/page")
        tab.page.evaluate(FETCH, "/fetch")
        target.wait("/fetch")
        assert len(target.requests) >= 5 and not any(carried(target.requests))
        tab.close()

    @pytest.mark.parametrize("name", ["Host", "Cookie", "Origin", "Referer"])
    def test_a_name_the_browser_controls_is_refused(self, stack, target, name):
        no_rules(stack)
        tab = stack.open(target.origin + "/")
        list_only(stack, target)  # the site and the key are fine, so the refusal is about the name
        before = len(target.requests)
        failed, reply = set_headers(tab, target, name=name)
        assert failed, reply
        assert (reply["error"], reply.get("field"), reply.get("reason")) == (
            "InvalidRequest", "headers", "name_forbidden"), reply
        assert stack.rules() == 0
        assert {r["path"] for r in target.requests[before:]} <= {"/favicon.ico"}  # the call itself sent nothing
        tab.page.goto(target.origin + "/page")
        tab.page.evaluate(FETCH, "/fetch")
        target.wait("/fetch")
        assert not shown(target.requests)
        failed, reply = set_headers(tab, target)  # the control: the same call with another name is accepted
        assert not failed, reply
        assert in_force(tab, target)
        tab.close()

    def test_an_unlisted_origin_is_refused_and_gets_no_value(self, stack, target, other):
        tab = start(stack, target)  # lists `target` alone

        def refused(site):
            failed, reply = set_headers(tab, site)
            assert failed, reply
            assert (reply["error"], reply["reason"], reply["key"], reply["origin"]) == (
                "SecretRefused", "site_not_listed", KEY, site.origin), reply
            assert "secrets.header_sites" in reply["next"], reply
        refused(other)
        assert stack.rules() == 2 and in_force(tab, target)  # the older set stays
        tab.page.goto(other.origin + "/page")
        tab.page.evaluate(FETCH, "/fetch")
        assert carried(other.wait("/page") + other.wait("/app.js") + other.wait("/fetch")) == [[], [], []]
        assert not any(carried(other.requests))
        # The control: the list alone decides, and an edit of it counts at the next set.
        list_only(stack, other)
        refused(target)
        failed, reply = set_headers(tab, other)
        assert not failed, reply
        assert in_force(tab, other) and not in_force(tab, target)
        tab.close()

    def test_a_capture_shows_the_name_and_hides_the_value(self, stack, target):
        tab = start(stack, target)
        failed, reply = tab.read()  # a capture refuses a document the lease has not read
        assert not failed, reply
        failed, reply = tab.call("page_capture_network", reload=True, window_ms=3000, until="window")
        assert not failed, reply
        assert carried(target.wait("/control", 3))[-1] == [VALUE]  # the reload the capture made
        path = Path(reply["path"])
        assert path.is_relative_to(stack.box.root), path
        assert holding([path], [VALUE]) == []
        entries = [json.loads(line) for line in path.read_text().splitlines()]
        values = [Hidden(value) for e in entries if e.get("url", "").endswith("/control")
                 for name, value in e["request_headers"].items() if name.lower() == NAME.lower()]
        assert values == ["[REDACTED]"], [e.get("url") for e in entries]
        tab.close()

    def test_the_value_is_in_no_reply_log_or_file(self, stack, target):
        tab = start(stack, target)
        tab.close()
        # What is searched is there: the set is audited by header name, and the broker's log has its first line.
        audit = (stack.box.state / "audit.jsonl").read_text()
        assert '"page_headers"' in audit and NAME.lower() in audit.lower()
        assert (stack.box.logs / "broker.log").stat().st_size > 0
        assert (stack.box.logs / "native-host.log").is_file()
        assert NAME in b"".join(stack.mcp.output).decode()
        assert stack.leaks() == []


def test_the_end_of_the_session_ends_the_headers(fresh):
    target = fresh.serve(pages())
    tab = start(fresh, target)
    failed, reply = fresh.call("browser_disconnect")
    assert not failed, reply
    no_rules(fresh)
    assert not in_force(tab, target)


def test_the_end_of_the_grant_ends_the_headers(fresh):
    target = fresh.serve(pages())
    tab = start(fresh, target)
    fresh.disconnect_popup()
    no_rules(fresh)
    assert not in_force(tab, target)


def test_a_worker_restart_ends_the_headers(fresh):
    target = fresh.serve(pages())
    tab = start(fresh, target)
    assert fresh.rules() == 2
    popup = fresh.restart_worker(tab.page)
    assert popup.evaluate(RULES) == 0
    assert not in_force(tab, target)


def test_the_alarm_removes_rules_that_apply_late(fresh):
    """Chrome answers neither session A's set nor, so, the clear after it, and applies the set later (#14102 N1).

    Simulated: the delay of that one call and its missing answer (KEEP_NEXT_SET). Real: the rules, the refusals, the
    alarm, the removal and every request. The extension's port keeps its worker running, and so does Playwright's
    debugging session. A worker that had stopped would remove the rules at its next start instead, before it opens a
    port (`test_a_worker_restart_ends_the_headers`); the checks after the wait fail then, since that is not the alarm's
    own removal.
    """
    target = fresh.serve(pages())
    tab, b = fresh.open(target.origin + "/"), fresh.attach()
    audit = fresh.box.state / "audit.jsonl"
    [first] = fresh.links()
    list_only(fresh, target)
    fresh.ask_worker(KEEP_NEXT_SET)
    failed, reply = set_headers(tab, target)
    assert failed and reply["error"] == "HeadersFailed", reply
    assert fresh.ask_worker(HAS_LATE_SET)
    # The broker drops the port only because the clear was not confirmed either. The rules come after the next port
    # has opened, since the extension removes every rule it finds before that.
    fresh.reconnected()
    [link] = until("one native host", 15, lambda: len(fresh.links()) == 1 and fresh.links())
    assert link != first
    failed, reply = b.call("browser_select", tab=tab.tab)
    assert failed and reply["error"] == "HeadersFailed", reply
    assert "not confirmed as removed" in reply["cause"] and reply["next"], reply
    assert (fresh.ask_worker(HELD), fresh.rules()) == ([tab.tab], 0)
    tab.page.evaluate(FETCH, "/fetch")

    def early():
        time.sleep(0.2)
        return fresh.ask_worker(ALARM) - time.time() * 1000 > 40_000
    # So a slow machine still shows the header in force before the alarm comes.
    until("a minute with 40 s left before its alarm", 90, early)
    due, audited = fresh.ask_worker(ALARM), audit.read_bytes()
    applied = fresh.ask_worker(LATE_SET)
    assert fresh.rules() == 2
    tab.page.evaluate(FETCH, "/fetch")
    assert carried(target.wait("/fetch", 2)) == [[], [VALUE]]

    # From here to `seen` the test only reads Chromium's rule list.
    def gone():
        time.sleep(0.2)
        return fresh.rules() == 0
    until("the alarm to remove the late rules", due / 1000 - time.time() + 45, gone)  # the next one is due after 60
    seen = time.time() * 1000
    print(f"live harness: the late rules were in force for {(seen - applied) / 1000:.1f} s and went"
          f" {(seen - due) / 1000:.1f} s after the alarm was due (read every 0.2 s)")
    assert applied < due <= seen
    assert fresh.ask_worker(ALARM) > due  # it fired
    until("the extension to stop holding the tab", 15, lambda: fresh.ask_worker(HELD) == [])
    assert fresh.ask_worker(HAS_LATE_SET), "the worker started anew"
    assert fresh.links() == {link}, "the port was lost"
    assert audit.read_bytes() == audited, "an agent's call reached the broker"
    tab.page.evaluate(FETCH, "/fetch")
    assert carried(target.wait("/fetch", 3)) == [[], [VALUE], []]
    failed, taken = b.call("browser_select", tab=tab.tab)
    assert not failed and taken["access"] is True, taken
    assert not in_force(tab, target)


@pytest.mark.parametrize("length", [100, 253])  # 253 is the longest DNS name
def test_an_origin_with_a_long_host_name_is_accepted(fresh, length):
    left, labels = length - len(".localhost"), []
    while left > 0:
        labels.append("a" * min(left, 63))
        left -= len(labels[-1]) + 1
    host = ".".join([*labels, "localhost"])
    assert len(host) == length
    target = fresh.serve(pages(), host=host, tls=fresh.tls)
    tab = start(fresh, target)
    tab.page.evaluate(FETCH, "/fetch")
    assert carried(target.wait("/fetch")) == [[VALUE]]
