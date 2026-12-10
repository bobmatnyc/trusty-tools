#!/usr/bin/env python3
"""Upload each numbered Trusty build to the existing internal TestFlight beta (#13125).

Why: every numbered iOS build goes to internal TestFlight (owner ruling, #13125).
What: archives the Trusty scheme, checks the archive's bundle ID, version and build,
exports with destination `upload` and internal-testing-only, then writes a
`<version>-<build>.uploaded` receipt under build/ios/TestFlight/ (gitignored), so a
repeat build uploads nothing. Signing and upload use the Apple account signed in to
Xcode. With no DEVELOPMENT_TEAM in Config/Local.xcconfig (a neutral clone) it uploads
nothing and exits 0. Bad arguments exit 2 (argparse); Xcode reports a failing postAction
but does not fail the build, so the effect is cosmetic.
Test: iPhone/Tools/test_publish_testflight.py.
"""
import argparse
import fcntl
import os
import plistlib
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "NativeSession"))
import local_ids  # noqa: E402

OUT = ROOT / "build/ios/TestFlight"
PROJECT = ROOT / "Trusty.xcodeproj"
TEMPLATE = Path(__file__).with_name("TestFlightExport.plist")
# Set on the archive build, as both an environment variable and a build setting, so
# the archive's own postAction run exits at once instead of queuing another upload.
GUARD = "TA_TESTFLIGHT_ARCHIVE"
CHILD_ENV = ("HOME", "USER", "LOGNAME", "PATH", "TMPDIR", "LANG", "DEVELOPER_DIR", "SSH_AUTH_SOCK",
             "DEVELOPMENT_TEAM")


def expected_bundle(config=local_ids.CONFIG, environ=os.environ):
    return local_ids.prefix("TA_APP_ID_PREFIX", config, environ) + ".iphoneprototype"


def check_archive(path, version, number, bundle):
    """Raise ValueError unless the archive is this bundle ID, version and build.

    The message names the differing fields only, never a value: a bundle ID is a
    per-installation identifier and the error lands in a log.
    """
    with (path / "Info.plist").open("rb") as handle:
        props = plistlib.load(handle)["ApplicationProperties"]
    fields = (("id", "CFBundleIdentifier", bundle), ("version", "CFBundleShortVersionString", version),
              ("build", "CFBundleVersion", number))
    differing = [name for name, key, want in fields if props.get(key) != want]
    if differing:
        raise ValueError("Archive differs from the request in: " + ", ".join(differing))


def export_options(team, out, template=TEMPLATE):
    """Write out/ExportOptions.plist: the template plus teamID. Refuse a template that is
    not an internal-only upload, or that already carries a team."""
    with template.open("rb") as handle:
        options = plistlib.load(handle)
    if "teamID" in options:
        raise ValueError(f"{template.name} must not carry a teamID; it comes from Config/Local.xcconfig")
    if options.get("destination") != "upload" or options.get("testFlightInternalTestingOnly") is not True:
        raise ValueError(f"{template.name} must upload to internal TestFlight testing only")
    options["teamID"] = team
    path = out / "ExportOptions.plist"
    with path.open("wb") as handle:
        plistlib.dump(options, handle)
    return path


def publish(version, number, archive, *, team, bundle, out=OUT, run=subprocess.run, environ=os.environ):
    """Archive (unless given one), check it, export and upload, write the receipt.
    Returns False when the receipt already exists and nothing ran."""
    label = f"{version}-{number}"
    receipt = out / f"{label}.uploaded"
    with (out / "publish.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if receipt.exists():
            print(f"Already uploaded {label}")
            return False
        if archive is None:
            archive = out / f"Release-{label}.xcarchive"
            if not (archive / "Info.plist").exists():
                run(["xcodebuild", "-quiet", "-project", str(PROJECT), "-scheme", "Trusty",
                     "-configuration", "Release", "-destination", "generic/platform=iOS",
                     "-derivedDataPath", str(out / "DerivedData"), "-archivePath", str(archive),
                     "-allowProvisioningUpdates", f"{GUARD}=1", "archive"],
                    cwd=ROOT, env=dict(environ, **{GUARD: "1"}), check=True)
        check_archive(archive, version, number, bundle)
        options = export_options(team, out)
        run(["xcodebuild", "-exportArchive", "-archivePath", str(archive),
             "-exportOptionsPlist", str(options), "-exportPath", str(out / f"Export-{label}"),
             "-allowProvisioningUpdates"], cwd=ROOT, check=True)
        receipt.touch()
        return True


def main(argv=None, environ=os.environ, config=local_ids.CONFIG, out=OUT,
         run=subprocess.run, spawn=subprocess.Popen):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("version")
    parser.add_argument("number")
    parser.add_argument("--enqueue", action="store_true", help="queue a detached upload (scheme postAction)")
    parser.add_argument("--archive", type=Path)
    args = parser.parse_args(argv)
    if not all(re.fullmatch(r"[0-9]+(?:\.[0-9]+)*", value) for value in (args.version, args.number)):
        parser.error("Expected a numeric marketing version and build number")
    if args.enqueue and environ.get(GUARD) == "1":
        return 0
    team = local_ids.team(config, environ)
    if not team:
        print("No DEVELOPMENT_TEAM in Config/Local.xcconfig; TestFlight upload skipped.")
        return 0
    out.mkdir(parents=True, exist_ok=True)
    label = f"{args.version}-{args.number}"
    if args.enqueue:
        if not (out / f"{label}.uploaded").exists():
            env = {key: environ[key] for key in CHILD_ENV if key in environ}
            with (out / f"{label}.publish.log").open("ab") as log:
                spawn([sys.executable, __file__, args.version, args.number], cwd=ROOT, env=env,
                      stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        return 0
    publish(args.version, args.number, args.archive, team=team,
            bundle=expected_bundle(config, environ), out=out, run=run, environ=environ)
    return 0


if __name__ == "__main__":
    sys.exit(main())
