"""Chromium flags every browser this package's tests launch must carry (#12446).

Why: on macOS a Playwright launch can start Chrome for Testing without a mock keychain, and each
launch then raises login-Keychain "Safe Storage" prompts on the owner's desktop.
What: `KEYCHAIN` keeps the profile's keys out of the login Keychain; `with_keychain(*args)` returns
`args` plus those flags, for every `launch` here. Named apart from the crate's `chromium_args` so the
two test trees never shadow each other's module.
Test: test_browser_args.py `test_the_keychain_flags_reach_chromium`.
"""

KEYCHAIN = ("--use-mock-keychain", "--password-store=basic")


def with_keychain(*args):
    """`args` followed by the keychain flags."""
    return [*args, *KEYCHAIN]
