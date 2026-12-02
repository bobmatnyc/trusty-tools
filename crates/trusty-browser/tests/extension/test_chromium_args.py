"""The keychain flags reach the browser the extension UATs launch (#12446).

Why: Playwright may drop or replace its own default flags; only Chromium's own record of its
command line proves `--use-mock-keychain` and `--password-store=basic` arrived.
What: launches one persistent context the way the UATs do (an extension loaded, the flags from
chromium_args), opens chrome://version and reads the command line it shows.
Test: `test_the_keychain_flags_reach_chromium`.
"""

import shutil
from pathlib import Path

import pytest

from chromium_args import KEYCHAIN, with_keychain

sync_api = pytest.importorskip("playwright.sync_api")

EXTENSION = Path(__file__).resolve().parents[2] / "extension"


def test_the_keychain_flags_reach_chromium(tmp_path):
    copy = tmp_path / "extension"
    shutil.copytree(EXTENSION, copy)
    with sync_api.sync_playwright() as driver:
        context = driver.chromium.launch_persistent_context(
            str(tmp_path / "profile"), channel="chromium", headless=True,
            args=with_keychain(f"--disable-extensions-except={copy}", f"--load-extension={copy}"))
        try:
            page = context.pages[0] if context.pages else context.new_page()
            page.goto("chrome://version")
            line = page.inner_text("#command_line")
        finally:
            context.close()
    for flag in KEYCHAIN:
        assert flag in line.split(), line
