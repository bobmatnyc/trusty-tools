"""Install the per-user Trusty mobile service and publish its signed routes only."""
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
from local_ids import prefix  # noqa: E402
from marin_usage import OWNER_LIMIT_USD, SETTINGS as MARIN_SETTINGS  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
STATE = Path.home() / "Library/Application Support/Trusty Mobile Gateway"
RUNTIME = STATE / "runtime"
LABEL = prefix("TA_SERVICE_ID_PREFIX") + ".mobile-gateway"
DOMAIN = f"gui/{os.getuid()}"
AGENT = Path.home() / "Library/LaunchAgents" / (LABEL + ".plist")
PORT = 47620
PROXY = f"http://127.0.0.1:{PORT}"
PYTHON = "/opt/homebrew/bin/python3"
# Every module mobile_gateway.py imports from this folder; test_install_modules.py checks the list.
MODULES = ("access_log.py", "gateway.py", "marin_speech.py", "marin_usage.py", "mobile_gateway.py",
           "mobile_sessions.py", "okg_reads.py", "okg_switch.py", "phone_reads.py", "speech_pauses.py", "spoken_numbers.py",
           "upstream_peer.py")
# #14837: owner limit 20 USD/day, from the one constant in marin_usage.py
MARIN_LIMIT_USD = OWNER_LIMIT_USD


def set_marin_limit(state):
    """Write MARIN_LIMIT_USD into the Marin settings in `state` when they name no limit; keep any other value."""
    path = state / MARIN_SETTINGS
    try:
        settings = json.loads(path.read_text())
    except FileNotFoundError:
        settings = {}
    if not isinstance(settings, dict):
        raise SystemExit(f"Unreadable Marin settings: {path}")
    if "spend_limit_usd" not in settings:
        settings["spend_limit_usd"] = MARIN_LIMIT_USD
        with tempfile.NamedTemporaryFile("w", dir=state, prefix=".marin-settings-", delete=False) as out:
            json.dump(settings, out)
        os.replace(out.name, path)


def run(*args):
    return subprocess.check_output(args, text=True)


# #14837: bootout returns before launchd removes the job; a bootstrap in that window fails with EIO (5).
GONE_WAIT_S = 20
NOT_FOUND = 113  # launchctl print: no such service


def launchctl(*args):
    """Run launchctl; on failure exit non-zero with the job, the status and its stderr tail."""
    result = subprocess.run(["launchctl", *map(str, args)], capture_output=True, text=True)
    if result.returncode != 0:
        tail = " | ".join(result.stderr.strip().splitlines()[-3:])
        raise SystemExit(f"launchctl {args[0]} {DOMAIN}/{LABEL} failed with status {result.returncode}: {tail}")
    return result.stdout


def job_loaded():
    """True while `launchctl print` finds the job, False once it reports 113; any other status exits."""
    result = subprocess.run(["launchctl", "print", f"{DOMAIN}/{LABEL}"], capture_output=True, text=True)
    if result.returncode == NOT_FOUND:
        return False
    if result.returncode != 0:
        tail = " | ".join(result.stderr.strip().splitlines()[-3:])
        raise SystemExit(f"launchctl print {DOMAIN}/{LABEL} failed with status {result.returncode}, "
                         f"which does not mean the job is gone: {tail}")
    return True


def wait_until_gone():
    """Poll until launchd has removed the job, at most GONE_WAIT_S seconds; then exit, never signalling it."""
    deadline = time.monotonic() + GONE_WAIT_S
    while job_loaded():
        if time.monotonic() >= deadline:
            raise SystemExit(f"{DOMAIN}/{LABEL} is still loaded {GONE_WAIT_S} s after bootout; not bootstrapping. "
                             "Check it with launchctl print and run the installer again.")
        time.sleep(0.25)


def main():
    os.umask(0o077)
    dns = json.loads(run("tailscale", "status", "--json"))["Self"]["DNSName"].rstrip(".")
    endpoint = f"{dns}:8443"
    status = json.loads(run("tailscale", "serve", "status", "--json")) or {}
    handlers = status.get("Web", {}).get(endpoint, {}).get("Handlers", {})
    if "8443" in status.get("TCP", {}) and (
        handlers != {"/": {"Proxy": PROXY}} or not status.get("AllowFunnel", {}).get(endpoint)
    ):
        raise SystemExit("Funnel port 8443 already belongs to a different route.")
    STATE.mkdir(mode=0o700, parents=True, exist_ok=True)
    RUNTIME.mkdir(mode=0o700, exist_ok=True)
    set_marin_limit(STATE)
    resources = ROOT / "Trusty Assistants.app/Contents/Resources"
    files = {name: ROOT / "NativeSession" / name for name in MODULES}
    files.update({"approve.swift": ROOT / "iPhone/Tools/approve.swift",
                  "enrollment.json": resources / "enrollment.json"})
    with tempfile.TemporaryDirectory(dir=STATE) as tmp:
        stage = Path(tmp)
        for name, source in files.items():
            shutil.copyfile(source, stage / name)
        run(PYTHON, "-I", stage / "mobile_gateway.py", "--help")
        (stage / "origin.txt").write_text(f"https://{endpoint}\n")
        agent = {"Label": LABEL, "ProgramArguments": [PYTHON, "-I", str(RUNTIME / "mobile_gateway.py"),
                 "serve", "--port", str(PORT)], "RunAtLoad": True, "KeepAlive": True,
                 "ThrottleInterval": 10, "Umask": 0o077, "StandardErrorPath": str(STATE / "service.log"),
                 # marin_speech runs tm from the repository that holds this app.
                 "EnvironmentVariables": {"TRUSTY_TOOLS_REPO": str(ROOT.parent)}}
        (stage / "agent.plist").write_bytes(plistlib.dumps(agent))
        if job_loaded():
            launchctl("bootout", f"{DOMAIN}/{LABEL}")
            wait_until_gone()  # #14837: bootstrap only once print reports 113
        for name in [*files, "origin.txt"]:
            os.replace(stage / name, RUNTIME / name)
        AGENT.parent.mkdir(parents=True, exist_ok=True)
        os.replace(stage / "agent.plist", AGENT)
    launchctl("bootstrap", DOMAIN, AGENT)  # #14837: a failure exits with the stderr tail
    for _ in range(40):
        info = run("launchctl", "print", f"{DOMAIN}/{LABEL}")
        pid = next((line.strip()[6:] for line in info.splitlines() if line.strip().startswith("pid = ")), "")
        if pid and subprocess.run(["/usr/sbin/lsof", "-nP", "-a", "-p", pid,
                "-iTCP@127.0.0.1:" + str(PORT), "-sTCP:LISTEN"], stdout=subprocess.DEVNULL).returncode == 0:
            break
        time.sleep(0.25)
    else:
        raise SystemExit("Mobile gateway did not start. Inspect " + str(STATE / "service.log"))
    try:
        urllib.request.urlopen(PROXY + "/api/threads", timeout=3)
    except urllib.error.HTTPError as error:
        if error.code not in (401, 403):
            raise
    else:
        raise SystemExit("Mobile gateway accepted an unsigned request.")
    run("tailscale", "funnel", "--bg", "--https=8443", PROXY)
    print(f"Mobile gateway is running at https://{endpoint}")


if __name__ == "__main__":
    main()
