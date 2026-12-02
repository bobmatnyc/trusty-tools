"""Round-trip authenticated wrapping through a fresh keyring item."""
import os

import pytest
from keyring.backends import macOS

from trusty_browser import vault


# #12451: `memory_keychain` replaces the login Keychain with a dict; the vault logic is unchanged.
def test_secret_is_bound_to_its_purpose_and_keychain(tmp_path, memory_keychain):
    os.chmod(tmp_path, 0o700)
    keyring = macOS.Keyring()  # the in-memory store `vault` now reads
    try:
        sealed = vault.seal(tmp_path, "ticket:travel", "clear-test-grant")
        assert "clear-test-grant" not in sealed
        assert vault.unseal(tmp_path, "ticket:travel", sealed) == "clear-test-grant"
        with pytest.raises(ValueError):
            vault.unseal(tmp_path, "ticket:personal", sealed)
        with pytest.raises(ValueError):
            vault.unseal(tmp_path, "ticket:travel", "clear-test-grant")
    finally:
        keyring.delete_password(vault.SERVICE, str(tmp_path.resolve()))
    assert memory_keychain == {}
    with pytest.raises(ValueError):
        vault.unseal(tmp_path, "ticket:travel", sealed)
