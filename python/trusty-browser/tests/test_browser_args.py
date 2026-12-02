"""The keychain flags reach the browser this package's tests launch (#12446).

Why: Playwright 1.60 adds `--use-mock-keychain` and `--password-store=basic` to every launch on
its own, so finding them anywhere in the command line proves nothing about `with_keychain`; and the
headless shell the suite runs refuses `chrome://version`.
What: launches Chromium the way the DOM tests do, with a per-run marker switch passed through
`with_keychain`, then reads the running browser process's own argv from `ps` and requires both
flags after the marker, where only the arguments this package passed can sit.
Test: `test_the_keychain_flags_reach_chromium`.
"""

import subprocess
import uuid

from browser_args import with_keychain
from playwright.sync_api import sync_playwright

# Literal, not `browser_args.KEYCHAIN`: a flag dropped there must fail here.
EXPECTED = ("--use-mock-keychain", "--password-store=basic")


def browser_argv(marker):
    """The argv of the one running browser process launched with `marker`."""
    table = subprocess.run(
        ["ps", "-ww", "-axo", "command="], capture_output=True, text=True, check=True
    ).stdout
    rows = [line.split() for line in table.splitlines()]
    # Child processes (renderer, GPU, network) carry `--type=`; the browser process does not.
    found = [r for r in rows if marker in r and not any(a.startswith("--type=") for a in r)]
    assert len(found) == 1, found
    return found[0]


def test_the_keychain_flags_reach_chromium():
    marker = f"--trusty-browser-args-probe={uuid.uuid4().hex}"  # a switch Chromium ignores
    with sync_playwright() as driver:
        browser = driver.chromium.launch(args=with_keychain(marker))
        try:
            argv = browser_argv(marker)
        finally:
            browser.close()
    ours = argv[argv.index(marker) + 1 :]
    for flag in EXPECTED:
        assert flag in ours, argv
