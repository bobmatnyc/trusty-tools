"""Approve an iPhone's public key and serve the signed gateway on this tailnet."""
import base64
import json
from pathlib import Path
import subprocess
import sys

root = Path(__file__).resolve().parents[2]
key = sys.argv[1] if len(sys.argv) == 2 else input("Paste the iPhone pairing key: ").strip()
if len(base64.b64decode(key, validate=True)) != 65:
    raise SystemExit("Invalid iPhone public key")
port = 47619
status = json.loads(subprocess.check_output(["tailscale", "serve", "status", "--json"]))
if str(port) in status.get("TCP", {}):
    raise SystemExit(f"Tailscale port {port} already has a service. Stop the previous pairing helper first.")
enrollment = root / "Trusty Assistants.app/Contents/Resources/enrollment.json"
with subprocess.Popen(["/opt/homebrew/bin/python3", "-I", root / "NativeSession/gateway.py",
                       "--phone-enrollment", enrollment], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as gateway:
    try:
        challenge = gateway.stdout.readline().decode().strip()
        if len(challenge) != 64:
            raise SystemExit("The enrolled Mac gateway could not start")
        proof = subprocess.check_output(["swift", root / "iPhone/Tools/approve.swift", key, challenge])
        gateway.stdin.write(proof + b"\n")
        gateway.stdin.flush()
        upstream = int(gateway.stdout.readline())
        print("Tap Connect to Mac on the phone. Keep this helper running. Control-C ends the session.", flush=True)
        subprocess.run(["tailscale", "serve", f"--https={port}", f"http://127.0.0.1:{upstream}"], check=True)
    finally:
        gateway.stdin.close()
