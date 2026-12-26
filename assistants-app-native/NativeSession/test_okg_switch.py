"""The switch that lets one paired device read the knowledge trees (#14392).

What: the switch on a temporary device store, through the local command and the Mac's pairing
route, and a gateway from before the switch on the same database.
Run: ``python3 -B -m unittest -v test_okg_switch`` from this directory.
"""

import io
import json
import sqlite3
import unittest
from contextlib import closing, redirect_stdout
from unittest import mock

import gateway
import mobile_gateway
import okg_switch
import test_mobile_gateway as harness

# The tables as a gateway from before the switch makes them (mobile_gateway.py at 4a63a85211).
OLD_TABLES = {"invites", "workspace_access", "devices"}


class SwitchTests(harness.GatewayHarness):
    def setUp(self):
        super().setUp()
        self.enroll()
        self.device = self.store.devices()[0]["id"]

    def allowed(self):
        return okg_switch.allowed(self.store, self.key)

    def approval(self):
        """Approve the same device again, as pairing it a second time does."""
        token = self.store.invite("https://example.test:8443")["token"]
        self.store.enroll(token, self.key)
        row = self.store.prepare_approval(self.device)
        text = "\n".join(["ta-session-v1", row["token"], self.store.enrollment["uid"], self.key])
        self.store.approve(row, harness.sign(self.owner, text))

    def tables(self):
        with closing(sqlite3.connect(self.store.path)) as db:
            return {name for name, in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}

    def command(self, *args):
        """Run ``mobile_gateway.py`` on this store; its JSON output."""
        folder = self.store.path.parent
        enrollment = folder / "enrollment.json"
        enrollment.write_text(json.dumps(self.store.enrollment))
        argv = ["mobile_gateway.py", "--state-dir", str(folder), "--enrollment", str(enrollment), *args]
        with mock.patch("sys.argv", argv), redirect_stdout(io.StringIO()) as out:
            mobile_gateway.main()
        return json.loads(out.getvalue())

    def test_the_switch_is_off_until_it_is_turned_on(self):
        self.assertFalse(self.allowed())
        okg_switch.turn(self.store, self.device, True)
        self.assertTrue(self.allowed())
        self.assertFalse(self.store.devices()[0]["workspace"])
        okg_switch.turn(self.store, self.device, False)
        self.assertFalse(self.allowed())

    def test_only_the_device_that_was_turned_on_reads(self):
        okg_switch.turn(self.store, self.device, True)
        self.assertFalse(okg_switch.allowed(self.store, harness.encode(self.other)))
        with self.assertRaises(ValueError):
            okg_switch.turn(self.store, "0" * 64, True)

    def test_a_revoked_or_newly_approved_device_starts_off_again(self):
        okg_switch.turn(self.store, self.device, True)
        self.approval()
        self.assertFalse(self.allowed())
        okg_switch.turn(self.store, self.device, True)
        self.assertTrue(self.store.revoke(self.device))
        self.assertFalse(self.allowed())
        self.approval()
        self.assertFalse(self.allowed())

    def test_the_local_command_turns_it_and_shows_it(self):
        self.assertEqual(self.command("okg", self.device, "on"), {"id": self.device, "okg": True})
        self.assertTrue(self.command("status")["devices"][0]["okg"])
        self.assertTrue(self.command("devices")[0]["okg"])
        self.assertTrue(self.allowed())
        self.assertEqual(self.command("okg", self.device, "off"), {"id": self.device, "okg": False})
        self.assertFalse(self.command("status")["devices"][0]["okg"])

    def test_the_mac_route_passes_the_switch_to_the_local_command(self):
        done = mock.Mock(stdout=json.dumps({"id": self.device, "okg": True}).encode())
        status = {"devices": [{"id": self.device, "fingerprint": self.device, "workspace": False, "okg": True,
                               "key": "k"}], "pending": []}
        with mock.patch("pathlib.Path.is_file", return_value=True), \
                mock.patch("gateway.subprocess.run", return_value=done) as run:
            body = json.dumps({"id": self.device, "enabled": True}).encode()
            self.assertEqual(gateway.administer_device("okg", body), {})
            self.assertEqual(run.call_args.args[0][-3:], ["okg", self.device, "on"])
            run.return_value = mock.Mock(stdout=json.dumps(status).encode())
            row, = gateway.administer_device("status", b"{}")["devices"]
        self.assertEqual(row, {"id": self.device, "fingerprint": self.device, "workspace": False, "okg": True})
        self.assertTrue(gateway.device_route.fullmatch("/api/paired-devices/okg"))

    def test_a_gateway_from_before_the_switch_opens_the_same_database(self):
        self.store.set_workspace(self.device, True)
        with closing(sqlite3.connect(self.store.path)) as db:
            before = {name: db.execute(f"SELECT * FROM {name}").fetchall() for name in sorted(OLD_TABLES)}
            schema = db.execute("SELECT name,sql FROM sqlite_master ORDER BY name").fetchall()
        self.assertEqual(self.tables(), OLD_TABLES)
        okg_switch.turn(self.store, self.device, True)
        self.assertEqual(self.tables(), OLD_TABLES | {"okg_access"})
        with closing(sqlite3.connect(self.store.path)) as db:
            # Nothing the old gateway reads has changed, neither rows nor columns.
            self.assertEqual({name: db.execute(f"SELECT * FROM {name}").fetchall() for name in before}, before)
            self.assertEqual([row for row in db.execute("SELECT name,sql FROM sqlite_master ORDER BY name")
                              if "okg_access" not in str(row)], schema)
        # The old gateway knows only ``Store``: it opens, lists, revokes and approves as before.
        old = mobile_gateway.Store(self.store.path.parent, self.store.enrollment)
        self.assertEqual([row["workspace"] for row in old.devices()], [True])
        self.assertTrue(old.revoke(self.device))
        self.approval()
        self.assertFalse(self.allowed(), "a switch from before the rollback does not come back")


if __name__ == "__main__":
    unittest.main()
