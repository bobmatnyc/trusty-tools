"""The switch that lets one paired device read one assistant's knowledge tree (#14392, #14438).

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

    def allowed(self, assistant="writer"):
        return okg_switch.allowed(self.store, self.key, assistant)

    def old_row(self):
        """The one switch for all assistants, on, as the gateway before #14438 wrote it."""
        with closing(sqlite3.connect(self.store.path)) as db, db:
            db.execute("CREATE TABLE IF NOT EXISTS okg_access (device TEXT PRIMARY KEY, approval TEXT NOT NULL)")
            db.execute("INSERT OR REPLACE INTO okg_access SELECT id,approval FROM devices")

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
        okg_switch.turn(self.store, self.device, "writer", True)
        self.assertTrue(self.allowed())
        self.assertFalse(self.store.devices()[0]["workspace"])
        okg_switch.turn(self.store, self.device, "writer", False)
        self.assertFalse(self.allowed())

    def test_only_the_device_that_was_turned_on_reads(self):
        okg_switch.turn(self.store, self.device, "writer", True)
        self.assertFalse(okg_switch.allowed(self.store, harness.encode(self.other), "writer"))
        with self.assertRaises(ValueError):
            okg_switch.turn(self.store, "0" * 64, "writer", True)

    def test_a_switch_opens_one_assistant(self):
        okg_switch.turn(self.store, self.device, "writer", True)
        self.assertEqual([self.allowed(name) for name in ("writer", "izzie", "Writer", "write", "")],
                         [True, False, False, False, False])
        okg_switch.turn(self.store, self.device, "izzie", True)
        okg_switch.turn(self.store, self.device, "writer", False)
        self.assertEqual([self.allowed("writer"), self.allowed("izzie")], [False, True])
        for name in ("", "*", "a.b", "a/b", "writer\n", "x" * 65):
            with self.subTest(name=name), self.assertRaises(ValueError):
                okg_switch.turn(self.store, self.device, name, True)

    def test_the_old_switch_for_all_opens_nothing(self):
        self.old_row()
        self.assertFalse(self.allowed())
        self.assertEqual(okg_switch.mark(self.store, self.store.devices())[0]["okg_assistants"], [])
        okg_switch.turn(self.store, self.device, "izzie", True)
        self.assertFalse(self.allowed())

    def test_the_first_look_removes_the_old_switch(self):
        """An older gateway after a downgrade must not open every tree again, also when nothing was changed."""
        for name, look in (("a read", self.allowed), ("the pane", lambda: self.command("status")),
                           ("a change", lambda: okg_switch.turn(self.store, self.device, "writer", False))):
            with self.subTest(name):
                self.old_row()
                self.assertIn("okg_access", self.tables())
                look()
                self.assertNotIn("okg_access", self.tables())

    def test_a_database_error_is_no_yes(self):
        okg_switch.turn(self.store, self.device, "writer", True)
        with mock.patch.object(self.store, "db", side_effect=sqlite3.OperationalError("locked")), \
                self.assertRaises(sqlite3.OperationalError):
            self.allowed()

    def test_the_old_request_without_an_assistant_opens_nothing(self):
        with mock.patch("gateway.subprocess.run") as run:
            for fields in ({"id": self.device, "enabled": True},
                           *({"id": self.device, "enabled": True, "assistant": name}
                             for name in (None, "", "*", ["writer"], "a.b", "writer\n"))):
                with self.subTest(fields=fields), self.assertRaises(ValueError):
                    gateway.administer_device("okg", json.dumps(fields).encode())
        run.assert_not_called()
        with mock.patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit) as end:
            self.command("okg", self.device, "on")
        self.assertEqual(end.exception.code, 2)
        self.assertEqual(okg_switch.mark(self.store, self.store.devices())[0]["okg_assistants"], [])

    def test_a_revoked_or_newly_approved_device_starts_off_again(self):
        okg_switch.turn(self.store, self.device, "writer", True)
        self.approval()
        self.assertFalse(self.allowed())
        okg_switch.turn(self.store, self.device, "writer", True)
        self.assertTrue(self.store.revoke(self.device))
        self.assertFalse(self.allowed())
        self.approval()
        self.assertFalse(self.allowed())

    def test_the_local_command_turns_it_and_shows_it(self):
        self.assertEqual(self.command("okg", self.device, "writer", "on"),
                         {"id": self.device, "assistant": "writer", "okg": True})
        row, = self.command("status")["devices"]
        self.assertEqual(row["okg_assistants"], ["writer"])
        self.assertNotIn("okg", row, "an older Mac app shows that as one switch for all")
        self.assertEqual(self.command("devices")[0]["okg_assistants"], ["writer"])
        self.assertTrue(self.allowed())
        self.assertEqual(self.command("okg", self.device, "writer", "off"),
                         {"id": self.device, "assistant": "writer", "okg": False})
        self.assertEqual(self.command("status")["devices"][0]["okg_assistants"], [])

    def test_the_mac_route_passes_the_switch_to_the_local_command(self):
        row = {"id": self.device, "fingerprint": self.device, "workspace": False}
        with mock.patch("pathlib.Path.is_file", return_value=True), mock.patch("gateway.subprocess.run") as run:
            run.return_value = mock.Mock(stdout=b"{}")
            body = json.dumps({"id": self.device, "assistant": "writer", "enabled": True}).encode()
            self.assertEqual(gateway.administer_device("okg", body), {})
            self.assertEqual(run.call_args.args[0][-4:], ["okg", self.device, "writer", "on"])
            # The second row is from an older pairing service: its one switch for all is not passed on.
            for sent, wanted in (({"okg_assistants": ["writer"]}, {"okg_assistants": ["writer"]}), ({"okg": True}, {})):
                status = {"devices": [{**row, **sent, "key": "k"}], "pending": []}
                run.return_value = mock.Mock(stdout=json.dumps(status).encode())
                self.assertEqual(gateway.administer_device("status", b"{}")["devices"], [{**row, **wanted}])
        self.assertTrue(gateway.device_route.fullmatch("/api/paired-devices/okg"))

    def test_a_gateway_from_before_the_switch_opens_the_same_database(self):
        self.store.set_workspace(self.device, True)
        with closing(sqlite3.connect(self.store.path)) as db:
            before = {name: db.execute(f"SELECT * FROM {name}").fetchall() for name in sorted(OLD_TABLES)}
            schema = db.execute("SELECT name,sql FROM sqlite_master ORDER BY name").fetchall()
        self.assertEqual(self.tables(), OLD_TABLES)
        okg_switch.turn(self.store, self.device, "writer", True)
        self.assertEqual(self.tables(), OLD_TABLES | {"okg_assistants"})
        with closing(sqlite3.connect(self.store.path)) as db:
            # Nothing the old gateway reads has changed, neither rows nor columns.
            self.assertEqual({name: db.execute(f"SELECT * FROM {name}").fetchall() for name in before}, before)
            self.assertEqual([row for row in db.execute("SELECT name,sql FROM sqlite_master ORDER BY name")
                              if "okg_assistants" not in str(row)], schema)
        # The old gateway knows only ``Store``: it opens, lists, revokes and approves as before.
        old = mobile_gateway.Store(self.store.path.parent, self.store.enrollment)
        self.assertEqual([row["workspace"] for row in old.devices()], [True])
        self.assertTrue(old.revoke(self.device))
        self.approval()
        self.assertFalse(self.allowed(), "a switch from before the rollback does not come back")


if __name__ == "__main__":
    unittest.main()
