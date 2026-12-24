"""A stand-in pinned node host-key file for the tests (#14140).

Why: the driver refuses every ssh while `$TC_KNOWN_HOSTS` is missing or
empty, so a test that builds or runs node argv needs a pinned file; the real
one (`~/.config/trusty-cloud/known_hosts.evo`) is never read or written here.
What: `pin_known_hosts()` writes a one-line file under /tmp, points
`TC_KNOWN_HOSTS` at it, sets `TC_NODE_HOST`, and returns the undo; a module passes it to
`unittest.addModuleCleanup` from `setUpModule`.
Test: `tests.test_live_fixes.HostKeyTests`.
"""
# #14140: pinned host-key fixture.

import os
import shutil
import tempfile
from pathlib import Path
from unittest import mock

LINE = "node.example.invalid ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTestsOnlyNotEvosRealKey00000000\n"


def pin_known_hosts():
    """Point `TC_KNOWN_HOSTS` at a fresh one-line file, set `TC_NODE_HOST`; return the undo."""
    tmp = Path(tempfile.mkdtemp(prefix="tck", dir="/tmp"))
    path = tmp / "known_hosts.evo"
    path.write_text(LINE)
    env = mock.patch.dict(os.environ, {"TC_KNOWN_HOSTS": str(path), "TC_NODE_HOST": "node.example.invalid"})
    env.start()

    def undo():
        env.stop()
        shutil.rmtree(tmp, True)

    return undo
