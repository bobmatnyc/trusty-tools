"""The live harness refuses a run whose secrets could come from, or go to, the owner's vaults (#14102).

Why: a wrong HOME or a missing variable would let a client start the installed secrets service, which opens the login
Keychain. What: breaks one property at a time and expects [`check_vault`] to name it; the search for a value finds
each form it looks for. The binaries are stand-in files and no process is started.
Run: python3 -m pytest -q crates/trusty-browser/tests/live/test_vault.py
Test: `test_a_sound_vault_passes`, `test_an_unsafe_vault_is_refused`, `test_a_value_is_found_in_each_form`,
`test_a_failed_assertion_hides_a_value`, `test_a_failed_assertion_hides_what_a_server_recorded`,
`test_only_the_named_sites_are_listed`,
`test_the_launcher_and_its_variables_are_the_ones_the_sources_name`.
"""

import json
import urllib.request

import pytest

from sandbox import BANNER, Refused, check
from stack import Hidden, Site
from test_page_headers_live import NAME, carried
from vault import EXTERNAL, LAUNCHER, PROJECT, SANDBOX_VARIABLES, VaultSandbox, VaultStack, check_vault, holding


@pytest.fixture
def box():
    made = VaultSandbox()
    made.browser_bin.write_bytes(BANNER.encode())
    made.mcp_bin.write_bytes(b"\0")
    made.secrets_bin.write_bytes(b"\0".join(SANDBOX_VARIABLES))
    try:
        yield made
    finally:
        made.remove()


def test_a_sound_vault_passes(box, tmp_path):
    browser = tmp_path / "Chromium"
    browser.write_bytes(b"")
    check(box, box.environment(), browser)
    check_vault(box)
    assert box.mcp_environment()[EXTERNAL] == "1"


def service_exists(box):
    box.service.mkdir(parents=True)
    box.secrets_socket.write_bytes(b"")


@pytest.mark.parametrize("spoil, message", [
    (lambda box: setattr(box, "mcp_environment", box.environment), "could start the installed secrets service"),
    (lambda box: setattr(box, "home", box.root / "home"), "would dial another secrets service"),
    (lambda box: setattr(box, "mcp_environment", lambda: box.environment(**{EXTERNAL: "1", "HOME": "/elsewhere"})),
     "could start the installed secrets service"),
    (service_exists, "already exists"),
    (lambda box: box.secrets_bin.write_bytes(b"an old build"), "no sandbox mode"),
])
def test_an_unsafe_vault_is_refused(box, spoil, message):
    spoil(box)
    with pytest.raises(Refused, match=message):
        check_vault(box)


def test_only_the_named_sites_are_listed(box):
    stack = VaultStack({})
    stack.box = box
    with pytest.raises(Refused, match="reads its sites elsewhere"):
        stack.list_sites({})
    box.settings.parent.mkdir(parents=True)
    box.settings.write_text("secrets:\n  default_backend: file\n")  # as the launcher leaves it
    for sites in ({"A": ["http://127.0.0.1:1"]}, {"B": ["http://localhost:2"]}):
        stack.list_sites(sites)
        assert json.loads(box.settings.read_text()) == {
            "secrets": {"default_backend": "file", "header_sites": {PROJECT: sites}}}


def test_a_value_is_found_in_each_form(tmp_path):
    texts = {"plain": "a user/7", "percent": "a%20user%2F7", "base64": "YSB1c2VyLzc=", "other": "a user/8"}
    for name, text in texts.items():
        (tmp_path / name).write_text(f"before {text} after")
    found = holding([*tmp_path.iterdir(), tmp_path / "gone"], ["a user/7"])
    assert sorted(found) == [str(tmp_path / name) for name in ("base64", "percent", "plain")]


def test_a_failed_assertion_hides_a_value():
    value = Hidden("a user/7")
    assert value == "a user/7" and json.dumps([value]) == '["a user/7"]'
    for wrong in ([["a", value]], {"/": [value]}):
        with pytest.raises(AssertionError) as failed:
            assert wrong == [], wrong
        assert "hidden" in str(failed.value) and "a user" not in str(failed.value)
    with pytest.raises(AssertionError) as failed:
        assert [[value], []] == [[], [value]]
    assert "hidden" in str(failed.value) and "a user" not in str(failed.value)


def test_a_failed_assertion_hides_what_a_server_recorded():
    site = Site({"/": b"ready"}, "127.0.0.1")
    try:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        opener.open(urllib.request.Request(site.origin + "/", headers={NAME: "a user/7"}), timeout=10).close()
        requests = site.wait("/")
    finally:
        site.close()
    assert carried(requests) == [["a user/7"]]
    for wrong in (lambda: carried(requests), lambda: requests, lambda: [r["headers"] for r in requests]):
        with pytest.raises(AssertionError) as failed:
            assert wrong() == [], requests
        assert "hidden" in str(failed.value) and "a user" not in str(failed.value)
    with pytest.raises(AssertionError) as failed:
        assert not any(carried(requests))
    assert "hidden" in str(failed.value) and "a user" not in str(failed.value)


def test_the_launcher_and_its_variables_are_the_ones_the_sources_name():
    text = LAUNCHER.read_text()
    assert all(name.decode() + "=" in text for name in SANDBOX_VARIABLES)
    assert 'CONSENT_SUBPATH=".trusty-tools/trusty-common/config.yaml"' in text  # VaultSandbox.settings
    assert f'@github.com:{PROJECT.partition("/")[0]}/' in text and 'name="sandbox-$i"' in text
    client = (LAUNCHER.parents[1] / "crates/trusty-secrets/src/server/client.rs").read_text()
    assert f'SECRETS_EXTERNAL_ENV: &str = "{EXTERNAL}"' in client
