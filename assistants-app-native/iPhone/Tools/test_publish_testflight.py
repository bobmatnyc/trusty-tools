"""publish-testflight.py decisions, with no network and no xcodebuild (#13125).

The command runner and the process spawner are injected, so every test records
the commands the script would run instead of running them.
"""
import importlib.util
import plistlib
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("publish-testflight.py")
spec = importlib.util.spec_from_file_location("publish_testflight", SCRIPT)
publish_testflight = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publish_testflight)

TEAM = "test-team"
PREFIX = "org.example.test"
BUNDLE = PREFIX + ".iphoneprototype"


def write_archive(path, bundle=BUNDLE, version="0.1", number="23"):
    path.mkdir(parents=True, exist_ok=True)
    props = {"CFBundleIdentifier": bundle, "CFBundleShortVersionString": version, "CFBundleVersion": number}
    with (path / "Info.plist").open("wb") as handle:
        plistlib.dump({"ApplicationProperties": props}, handle)


class Recorder:
    """Stands in for subprocess.run; the archive command writes a fake archive."""

    def __init__(self, bundle=BUNDLE):
        self.calls = []
        self.bundle = bundle

    def __call__(self, command, **kwargs):
        self.calls.append((command, kwargs))
        if command[-1] == "archive":
            write_archive(Path(command[command.index("-archivePath") + 1]), self.bundle)


class FailingExport(Recorder):
    """The archive succeeds; the export (upload) step fails like xcodebuild would."""

    def __call__(self, command, **kwargs):
        super().__call__(command, **kwargs)
        if command[1] == "-exportArchive":
            raise subprocess.CalledProcessError(70, command)


class Base(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.config = Path(tmp.name) / "Config"
        self.out = Path(tmp.name) / "out"
        self.config.mkdir()
        (self.config / "Shared.xcconfig").write_text("TA_APP_ID_PREFIX = io.neutral\n")
        self.spawned = []

    def local(self, team=TEAM):
        (self.config / "Local.xcconfig").write_text(f"DEVELOPMENT_TEAM = {team}\nTA_APP_ID_PREFIX = {PREFIX}\n")

    def main(self, *argv, environ=None, run=None):
        return publish_testflight.main(list(argv), environ=environ or {}, config=self.config, out=self.out,
                                       run=run or Recorder(), spawn=lambda *a, **k: self.spawned.append((a[0], k)))


class NeutralClone(Base):
    def test_no_team_exits_zero_and_runs_nothing(self):
        for argv in (("0.1", "23"), ("0.1", "23", "--enqueue")):
            run = Recorder()
            self.assertEqual(self.main(*argv, run=run), 0)
            self.assertEqual(run.calls, [])
        self.assertEqual(self.spawned, [])
        self.assertFalse(self.out.exists())

    def test_example_placeholder_counts_as_no_team(self):
        self.local("YOUR_TEAM_ID")
        self.assertEqual(self.main("0.1", "23", "--enqueue"), 0)
        self.assertEqual(self.spawned, [])

    def test_archive_guard_stops_the_postaction_recursion(self):
        self.local()
        self.assertEqual(self.main("0.1", "23", "--enqueue", environ={"TA_TESTFLIGHT_ARCHIVE": "1"}), 0)
        self.assertEqual(self.spawned, [])


class Receipt(Base):
    def test_new_build_archives_exports_and_writes_receipt(self):
        self.local()
        run = Recorder()
        self.assertEqual(self.main("0.1", "23", run=run), 0)
        archive, export = (command for command, _ in run.calls)
        self.assertIn("TA_TESTFLIGHT_ARCHIVE=1", archive)
        self.assertEqual(run.calls[0][1]["env"]["TA_TESTFLIGHT_ARCHIVE"], "1")
        options = Path(export[export.index("-exportOptionsPlist") + 1])
        self.assertEqual(options, self.out / "ExportOptions.plist")
        self.assertTrue((self.out / "0.1-23.uploaded").exists())

    def test_repeat_build_uploads_nothing(self):
        self.local()
        self.out.mkdir()
        (self.out / "0.1-23.uploaded").touch()
        run = Recorder()
        self.assertEqual(self.main("0.1", "23", run=run), 0)
        self.assertEqual(self.main("0.1", "23", "--enqueue", run=run), 0)
        self.assertEqual(run.calls, [])
        self.assertEqual(self.spawned, [])

    def test_enqueue_spawns_one_detached_publish_without_prefix_env(self):
        self.local()
        self.assertEqual(self.main("0.1", "23", "--enqueue", environ={"HOME": "h", "TA_APP_ID_PREFIX": "x"}), 0)
        ((command, kwargs),) = self.spawned
        self.assertEqual(command[-2:], ["0.1", "23"])
        self.assertEqual(kwargs["env"], {"HOME": "h"})
        self.assertTrue(kwargs["start_new_session"])
        self.assertTrue((self.out / "0.1-23.publish.log").exists())


class Identity(Base):
    def test_bundle_mismatch_is_refused_before_export(self):
        self.local()
        run = Recorder(bundle="org.example.other.iphoneprototype")
        with self.assertRaises(ValueError) as caught:
            self.main("0.1", "23", run=run)
        message = str(caught.exception)
        self.assertIn("id", message)
        for value in ("org.example", "iphoneprototype", PREFIX, "0.1", "23"):
            self.assertNotIn(value, message)
        self.assertEqual([command[-1] for command, _ in run.calls], ["archive"])
        self.assertFalse((self.out / "0.1-23.uploaded").exists())

    def test_version_mismatch_on_given_archive_is_refused(self):
        self.local()
        archive = self.out / "given.xcarchive"
        write_archive(archive, number="22")
        run = Recorder()
        with self.assertRaises(ValueError) as caught:
            self.main("0.1", "23", "--archive", str(archive), run=run)
        self.assertTrue(str(caught.exception).endswith(": build"), str(caught.exception))
        self.assertEqual(run.calls, [])

    def test_failed_export_leaves_no_receipt(self):
        self.local()
        run = FailingExport()
        with self.assertRaises(subprocess.CalledProcessError):
            self.main("0.1", "23", run=run)
        self.assertEqual([command[1] for command, _ in run.calls], ["-quiet", "-exportArchive"])
        self.assertFalse((self.out / "0.1-23.uploaded").exists())


class Template(Base):
    def test_tracked_template_is_internal_upload_without_team(self):
        with publish_testflight.TEMPLATE.open("rb") as handle:
            options = plistlib.load(handle)
        self.assertNotIn("teamID", options)
        self.assertEqual(options["destination"], "upload")
        self.assertIs(options["testFlightInternalTestingOnly"], True)

    def test_fill_adds_team_and_keeps_internal_only(self):
        self.out.mkdir()
        path = publish_testflight.export_options(TEAM, self.out)
        with path.open("rb") as handle:
            options = plistlib.load(handle)
        self.assertEqual(options["teamID"], TEAM)
        self.assertIs(options["testFlightInternalTestingOnly"], True)

    def test_fill_refuses_team_bearing_or_external_template(self):
        self.out.mkdir()
        for bad in ({"destination": "upload", "testFlightInternalTestingOnly": True, "teamID": "x"},
                    {"destination": "upload", "testFlightInternalTestingOnly": False},
                    {"destination": "export", "testFlightInternalTestingOnly": True}):
            template = self.out / "bad.plist"
            with template.open("wb") as handle:
                plistlib.dump(bad, handle)
            with self.assertRaises(ValueError):
                publish_testflight.export_options(TEAM, self.out, template)


if __name__ == "__main__":
    unittest.main()
