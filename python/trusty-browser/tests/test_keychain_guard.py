"""The conftest guard refuses the login Keychain and the memory keyring stays clear of it (#12451)."""

import os
import sys

import pytest
from conftest import GUARDED, LoginKeychainReached, api
from keyring.backends.macOS import Keyring

from trusty_browser import vault

pytestmark = pytest.mark.skipif(
    sys.platform != "darwin" or api is None, reason="the login Keychain is macOS-only"
)


def test_the_guard_refuses_every_login_keychain_call(login_keychain_guard):
    # Prove the patch is in place before any call, so a broken guard cannot reach the Keychain.
    assert all(getattr(getattr(api, n), "login_keychain_guard", False) for n in GUARDED)
    real = Keyring()  # the real backend class, imported at module load like the old tests did
    for call in (
        lambda: real.get_password(vault.SERVICE, "guard-probe"),
        lambda: real.set_password(vault.SERVICE, "guard-probe", "x"),
        lambda: real.delete_password(vault.SERVICE, "guard-probe"),
    ):
        with pytest.raises(LoginKeychainReached):
            call()
    # set_password deletes first, so it refuses at SecItemDelete.
    assert login_keychain_guard == ["SecItemCopyMatching", "SecItemDelete", "SecItemDelete"]
    login_keychain_guard.clear()  # the refusals were expected; let teardown pass


def test_memory_keychain_serves_the_vault_without_the_guard_tripping(
    tmp_path, memory_keychain, login_keychain_guard
):
    os.chmod(tmp_path, 0o700)
    sealed = vault.seal(tmp_path, "ticket:travel", "x")
    assert list(memory_keychain) == [(vault.SERVICE, str(tmp_path.resolve()))]
    assert vault.unseal(tmp_path, "ticket:travel", sealed) == "x"
    assert login_keychain_guard == []
