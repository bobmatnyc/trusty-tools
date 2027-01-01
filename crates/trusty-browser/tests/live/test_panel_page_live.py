"""The page attached to an Architect panel message, through every real part (#14813).

Why: the Rust tests fake the extension and the caller's processes, and the Chromium tests fake the broker. Neither
shows that the panel's frame is the one the broker takes, or that the MCP server of a named session opens the page.
What: the owner sends a message from architect_panel.html with a page of a loopback server in front. Another
session's `browser_panel_page` is refused. The one that runs under `claude --name <the configured name>` gets a
lease, clicks, and is refused after a single-page route change; the page then has no further event. The test's
marker, in the page's title, address and text, is in no file the broker writes.
Beyond the fakes stack.py lists: `claude` is a shell with that name and those arguments, which starts the MCP server;
and the panel is a tab of its own that is told which window is its own, since headless Chromium opens no side panel.
Opt-in, as test_replace_text_live.py says; run it the same way.
Test: `test_the_architect_opens_the_page_the_owner_sent_and_only_that_page`.
"""

import json
import os
from unittest import mock

import pytest

import stack as harness
from sandbox import until
from stack import EMAIL, LIVE_ONLY, ORIGIN, Stack

pytestmark = LIVE_ONLY

SESSION = "synthetic-architect"
MARK = "SYNTHETIC-7Q"
PAGE = f"""<!doctype html><title>{MARK} title</title><p>{MARK} text</p><button>Save</button>
<input aria-label="Name"><script>const log = [];
for (const type of ["mousedown", "click", "keydown", "input"]) document.addEventListener(type, () => log.push(type), true);
</script>""".encode()
SHOWN = "() => [...document.querySelectorAll('#page-title, #page-note, #notice, .page-state')].map(e => e.textContent)"


def says(panel, words):
    """Wait until the panel shows `words`; the extension's own policy forbids Playwright's wait_for_function."""
    seen = []

    def found():
        seen[:] = panel.evaluate(SHOWN)
        return any(words in text for text in seen)
    try:
        until(f"the panel to say {words!r}", 30, found)
    except TimeoutError as error:
        error.add_note(f"it says {seen}")
        raise


def architect(stack):
    """An MCP session whose server was started by `claude --name SESSION`."""
    popen = harness.subprocess.Popen

    def under_claude(args, **options):
        # The shell stays the parent: `exit` keeps bash from replacing itself with the server.
        return popen(["claude", "-c", 'shift 2; "$@"; exit $?', "claude", "--name", SESSION, *args],
                     executable="/bin/bash", **options)
    with mock.patch.object(harness.subprocess, "Popen", under_claude):
        return stack.attach()


def row_of(inbox):
    """The `row_id` of the one row in the inbox."""
    def rows():
        return [json.loads(line) for file in inbox.rglob("*") if file.is_file()
                for line in file.read_text().splitlines() if line.startswith("{")]
    [row] = until("the inbox row", 10, rows)
    return row["row_id"]


def test_the_architect_opens_the_page_the_owner_sent_and_only_that_page():
    with Stack() as stack:
        inbox = stack.box.root / "inbox"
        inbox.mkdir(mode=0o700)
        config = stack.box.state / "panel.json"
        with open(os.open(config, os.O_CREAT | os.O_WRONLY, 0o600), "w") as file:
            json.dump({"architect_inbox": str(inbox), "owner_emails": [EMAIL], "architect_session": SESSION}, file)
        site = stack.serve({f"/{MARK}": PAGE})
        panel = stack.context.new_page()  # before the page's window, or Chromium would open it as a tab in there
        [worker] = stack.context.service_workers
        with stack.context.expect_page() as opened:
            window = worker.evaluate("async url => (await chrome.windows.create({url})).id", f"{site.origin}/{MARK}")
        page = opened.value
        page.wait_for_load_state()

        panel.add_init_script(f"chrome.windows.getCurrent = async () => ({{id:{window}}});")
        panel.goto(ORIGIN + "/architect_panel.html")
        says(panel, f"{MARK} title")
        assert panel.locator("#page-site").inner_text() == site.origin.removeprefix("http://")
        panel.locator("#text").fill("please look")
        panel.locator("#send").click()
        says(panel, "has not opened it yet")
        row = row_of(inbox)

        failed, reply = stack.call("browser_panel_page", row_id=row)
        assert failed and reply["error"] == "NotArchitect", reply
        agent = architect(stack)
        failed, reply = agent.call("browser_panel_page", row_id=row)
        assert not failed, reply
        assert reply["untrusted_page_output"] == {
            "origin": site.origin, "url": f"{site.origin}/{MARK}", "title": f"{MARK} title"}, reply
        lease = reply["lease"]
        says(panel, "The Architect opened it.")

        failed, read = agent.call("page_read", lease=lease)
        assert not failed and MARK in json.dumps(read), read
        ref = {e["name"]: e["ref"] for e in read["elements"]}
        failed, reply = agent.call("page_click", lease=lease, ref=ref["Save"])
        assert not failed, reply
        assert page.evaluate("log.join()") == "mousedown,click"
        failed, reply = agent.call("page_type", lease=lease, ref=ref["Name"], text="a")
        assert not failed, reply
        failed, reply = agent.call("page_navigate", lease=lease, url=site.origin + "/")
        assert failed and reply["error"] == "NotAllowedOnAttachedPage", reply

        page.evaluate("history.pushState({}, '', '/other'); log.length = 0")
        for tool, args in (("page_click", {"ref": ref["Save"]}), ("page_type", {"ref": ref["Name"], "text": "b"}),
                           ("page_read", {}), ("browser_panel_page", {"row_id": row})):
            failed, reply = agent.call(tool, **({} if tool == "browser_panel_page" else {"lease": lease}), **args)
            assert failed and reply["error"] == "DocumentChanged", (tool, reply)
            assert MARK not in json.dumps(reply) and "/other" not in json.dumps(reply), (tool, reply)
        assert page.evaluate("[log.length, document.querySelector('input').value]") == [0, "a"]
        says(panel, "The page changed")

        for folder in (inbox, stack.box.state, stack.box.logs):
            for file in folder.rglob("*"):
                if file.is_file() and not file.is_relative_to(stack.box.state / "extension"):
                    assert MARK.encode() not in file.read_bytes(), file
