"""The keychain flags reach the browser this package's tests launch (#12446).

Why: Playwright may drop or replace its own default flags; only Chromium's own record of its
command line proves `--use-mock-keychain` and `--password-store=basic` arrived.
What: launches Chromium the way the DOM tests do (flags from browser_args), opens chrome://version
and reads the command line it shows.
Test: `test_the_keychain_flags_reach_chromium`.
"""

from browser_args import KEYCHAIN, with_keychain
from playwright.sync_api import sync_playwright


def test_the_keychain_flags_reach_chromium():
    with sync_playwright() as driver:
        browser = driver.chromium.launch(args=with_keychain())
        try:
            page = browser.new_page()
            page.goto("chrome://version")
            line = page.inner_text("#command_line")
        finally:
            browser.close()
    for flag in KEYCHAIN:
        assert flag in line.split(), line
