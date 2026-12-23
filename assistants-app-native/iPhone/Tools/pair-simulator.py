"""Authorize one booted simulator launch using the existing Mac enrollment."""
import base64
import json
import os
import subprocess
import sys
import time
from pathlib import Path

root = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(root / "NativeSession"))
from local_ids import prefix  # noqa: E402

device = sys.argv[1]
bundle = prefix("TA_APP_ID_PREFIX") + ".iphoneprototype"
container = Path(subprocess.check_output(["xcrun", "simctl", "get_app_container", device, bundle, "data"], text=True).strip())
pair = container / "Library/Application Support/SimulatorPair"
request = pair / "request"
for _ in range(300):
    if request.exists():
        break
    time.sleep(0.2)
key = request.read_text()
if len(base64.b64decode(key, validate=True)) != 65:
    raise ValueError("Invalid simulator public key")
gateway = root / "Trusty Assistants.app/Contents/Resources/gateway.py"
with subprocess.Popen(["/opt/homebrew/bin/python3", "-I", gateway], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
    try:
        challenge = proc.stdout.readline().decode().strip()
        proof = subprocess.check_output(["swift", root / "iPhone/Tools/approve.swift", key, challenge])
        proc.stdin.write(proof + b"\n")
        proc.stdin.flush()
        port = int(proc.stdout.readline())
        temp = pair / "grant.tmp"
        temp.write_text(json.dumps({"port": port, "challenge": challenge, "key": key, "identity": json.loads(gateway.with_name("enrollment.json").read_text())["publicKey"]}))
        os.replace(temp, pair / "grant")
        print("Simulator session authorized.", flush=True)
        while request.exists() and request.read_text() == key and proc.poll() is None:
            if bundle not in subprocess.check_output(["xcrun", "simctl", "spawn", device, "launchctl", "list"], text=True):
                break
            time.sleep(2)
    finally:
        proc.stdin.close()
        proc.terminate()
