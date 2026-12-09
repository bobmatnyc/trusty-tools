"""The keychain flags reach the browser the extension UATs launch (#12446).

Why: Playwright 1.60 adds `--use-mock-keychain` and `--password-store=basic` to every launch on
its own, so finding them anywhere in the command line proves nothing about `with_keychain`.
What: launches one persistent context the way the UATs do (an extension loaded, the flags from
chromium_args) plus a per-run marker switch, then reads the running browser process's own argv
from `ps` and requires both flags after the marker, where only the arguments the UATs pass can sit.
Test: `test_the_keychain_flags_reach_chromium`.
"""

import shutil
import subprocess
import uuid
from pathlib import Path

import pytest

from chromium_args import with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

EXTENSION = Path(__file__).resolve().parents[2] / "extension"
# Literal, not `chromium_args.KEYCHAIN`: a flag dropped there must fail here.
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


def test_the_keychain_flags_reach_chromium(tmp_path):
    copy = tmp_path / "extension"
    shutil.copytree(EXTENSION, copy)
    marker = f"--trusty-browser-args-probe={uuid.uuid4().hex}"  # a switch Chromium ignores
    with sync_api.sync_playwright() as driver:
        context = driver.chromium.launch_persistent_context(
            str(tmp_path / "profile"), channel="chromium", headless=True,
            args=with_keychain(f"--disable-extensions-except={copy}", f"--load-extension={copy}",
                               marker))
        try:
            argv = browser_argv(marker)
        finally:
            context.close()
    ours = argv[argv.index(marker) + 1 :]
    for flag in EXPECTED:
        assert flag in ours, argv
