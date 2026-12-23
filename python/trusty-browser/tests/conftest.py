"""Keep every trusty-browser test off the owner's login Keychain (#12451).

Why: `vault` seals with `keyring.backends.macOS.Keyring`, so a test that reaches it unpatched
creates, reads and deletes items in the real login Keychain and can raise a desktop dialog.
What: the autouse `login_keychain_guard` replaces the Security-framework calls every macOS
keyring path ends in (`SecItemCopyMatching`, `SecItemAdd`, `SecItemDelete`) with a function
that records the call and raises `LoginKeychainReached`, then fails the test at teardown if
anything reached it. `memory_keychain` swaps the vault's `Keyring` for a dict-backed store.
Test: test_keychain_guard.py `test_the_guard_refuses_every_login_keychain_call`,
`test_memory_keychain_serves_the_vault_without_the_guard_tripping`.
"""

import pytest
from keyring.backends import macOS
from keyring.errors import PasswordDeleteError

try:
    from keyring.backends.macOS import api
except Exception:  # not macOS: the Security framework, and the Keychain, are absent
    api = None

GUARDED = ("SecItemCopyMatching", "SecItemAdd", "SecItemDelete")


class LoginKeychainReached(BaseException):
    """A test reached the real login Keychain.

    BaseException, so `vault`'s `except ValueError`/`KeyringError` and a test's
    `pytest.raises(ValueError)` cannot absorb it.
    """


@pytest.fixture(autouse=True)
def login_keychain_guard(monkeypatch):
    """Yield the list of refused Keychain calls; fail the test if any were made."""
    hits: list[str] = []
    if api is not None:
        for name in GUARDED:

            def refuse(*_args, _name=name):
                hits.append(_name)
                raise LoginKeychainReached(f"{_name}: a test reached the login Keychain")

            refuse.login_keychain_guard = True
            monkeypatch.setattr(api, name, refuse)
    yield hits
    if hits:
        pytest.fail(f"test reached the login Keychain through {hits} (#12451)")


@pytest.fixture
def memory_keychain(monkeypatch):
    """Point the vault at an in-memory keyring; yield its `(service, user) -> secret` dict."""
    items: dict[tuple[str, str], str] = {}

    class MemoryKeyring:
        # Plain class: a KeyringBackend subclass would register itself as a real backend.
        def get_password(self, service, username):
            return items.get((service, username))

        def set_password(self, service, username, password):
            items[(service, username)] = password

        def delete_password(self, service, username):
            if items.pop((service, username), None) is None:
                raise PasswordDeleteError("item not found")

    # `vault._key` imports `Keyring` from this module at call time, so it gets the fake.
    monkeypatch.setattr(macOS, "Keyring", MemoryKeyring)
    return items
