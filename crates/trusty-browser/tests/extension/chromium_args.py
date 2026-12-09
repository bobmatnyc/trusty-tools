"""Chromium flags every browser this test directory launches must carry (#12446, #12440).

Why: on macOS a Playwright persistent (extension) context started Chrome for Testing without a
mock keychain, and each launch raised login-Keychain "Safe Storage" prompts on the owner's desktop.
What: `KEYCHAIN` keeps the profile's keys out of the login Keychain; `with_keychain(*args)` returns
`args` plus those flags, for every `launch` and `launch_persistent_context` here.
Test: test_chromium_args.py `test_the_keychain_flags_reach_chromium`.
"""

KEYCHAIN = ("--use-mock-keychain", "--password-store=basic")


def with_keychain(*args):
    """`args` followed by the keychain flags."""
    return [*args, *KEYCHAIN]
