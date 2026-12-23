"""The live harness refuses to start when a run could reach outside its own directory (#14053).

Why: these refusals keep the harness away from the owner's browser, broker and Keychain, so each must be able to
fail. What: breaks one property of a sound sandbox at a time and expects [`check`] to name it. The binary and the
browser are stand-in files; nothing of the product is started (`ps` and a `sleep` are).
Run: python3 -m pytest -q crates/trusty-browser/tests/live/test_sandbox.py
Test: `test_a_sound_sandbox_passes`, `test_the_binaries_are_copied_and_their_hashes_recorded`,
`test_an_unsafe_run_is_refused`,
`test_the_installed_chrome_is_refused`, `test_only_this_runs_processes_are_ended`.
"""

import hashlib
import shutil
import subprocess

import pytest

from sandbox import BANNER, BIN_DIR, SEAMS, Processes, Refused, Sandbox, check


@pytest.fixture
def box():
    made = Sandbox()
    made.browser_bin.write_bytes(b"\0" + BANNER.encode() + b"\0")
    made.mcp_bin.write_bytes(b"\0")
    try:
        yield made
    finally:
        made.remove()


@pytest.fixture
def browser(tmp_path):
    path = tmp_path / "Chromium.app" / "Contents" / "MacOS" / "Chromium"
    path.parent.mkdir(parents=True)
    path.write_bytes(b"")
    return path


def test_a_sound_sandbox_passes(box, browser):
    check(box, box.broker_environment(), browser)


def test_the_binaries_are_copied_and_their_hashes_recorded(box, tmp_path, monkeypatch):
    monkeypatch.delenv(BIN_DIR, raising=False)
    with pytest.raises(Refused, match="is not set"):
        box.install_binaries()
    monkeypatch.setenv(BIN_DIR, str(tmp_path))
    with pytest.raises(Refused, match="is missing"):
        box.install_binaries()
    built = {"trusty-browser": b"broker", "trusty-browser-mcp": b"mcp"}
    for name, data in built.items():
        (tmp_path / name).write_bytes(data)
    box.install_binaries()
    assert box.hashes == {name: hashlib.sha256(data).hexdigest() for name, data in built.items()}
    assert box.browser_bin.read_bytes() == b"broker"


def state_elsewhere(box, _env, elsewhere):
    shutil.rmtree(box.state)
    box.state.symlink_to(elsewhere)


@pytest.mark.parametrize("spoil, message", [
    (state_elsewhere, "outside"),
    (lambda box, env, _: (box.state / "agent.sock").write_bytes(b""), "already exists"),
    (lambda box, env, _: box.root.chmod(0o755), "not a private directory"),
    (lambda box, env, _: env.pop(SEAMS), "test mode is off"),
    (lambda box, env, _: box.browser_bin.write_bytes(b"a release build"), "without its test mode"),
    (lambda box, env, _: env.update(HTTPS_PROXY="http://127.0.0.1:1"), "not the allowlist"),
    (lambda box, env, elsewhere: env.update(HOME=str(elsewhere)), "HOME is"),
])
def test_an_unsafe_run_is_refused(box, browser, tmp_path, spoil, message):
    env = box.broker_environment()
    spoil(box, env, tmp_path)
    with pytest.raises(Refused, match=message):
        check(box, env, browser)


def test_the_installed_chrome_is_refused(box, browser):
    chrome = browser.rename(browser.with_name("Google Chrome"))
    with pytest.raises(Refused, match="not a Chromium"):
        check(box, box.broker_environment(), chrome)


def test_only_this_runs_processes_are_ended(box, browser):
    earlier = subprocess.Popen(["/bin/sleep", "60"])
    try:
        mine = Processes(box, browser)
        started = subprocess.Popen(["/bin/sleep", "61"])
        try:
            assert list(mine.note().values()) == ["/bin/sleep 61"]
            assert mine.end() == ["/bin/sleep 61"]  # after its 10 s wait for a voluntary exit
            assert started.wait(timeout=5) != 0
        finally:
            started.kill()
        assert earlier.poll() is None
    finally:
        earlier.kill()
        earlier.wait(timeout=5)
