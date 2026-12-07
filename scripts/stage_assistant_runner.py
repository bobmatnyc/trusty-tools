#!/usr/bin/env python3
"""Stage a single launchd plist from this host's existing assistant agents."""
import argparse
import os
from pathlib import Path
import plistlib


def definition(agents, executable):
    if not executable.is_absolute() or not executable.is_file() or not os.access(executable, os.X_OK):
        raise ValueError("--ta must name an absolute executable")
    files = sorted(agents.glob("com.trusty.assistants.ask.*.plist"))
    if not files:
        raise ValueError("no assistant agents to migrate")
    baseline = None
    for path in files:
        with path.open("rb") as f:
            old = plistlib.load(f)
        if old["Label"] != path.stem:
            raise ValueError(f"unexpected service label in {path}")
        env = old["EnvironmentVariables"].copy()
        # The new service uses the same default info-level filter for every worker.
        env.pop("RUST_LOG", None)
        settings = (env, old.get("WorkingDirectory"))
        if baseline is not None and baseline != settings:
            raise ValueError(f"assistant environments differ in {path}; resolve isolation before migrating")
        baseline = settings
    env, cwd = baseline
    for name in ("HOME", "TA_ASSISTANTS_DIR", "TRUSTY_DATA_DIR_OVERRIDE"):
        if not Path(env.get(name, "")).is_absolute():
            raise ValueError(f"missing absolute {name} in assistant agent configuration")
    log = Path(env["HOME"]) / "Library/Logs/trusty-assistants/runner.log"
    result = {"Label": "com.trusty.assistants.runner",
              "ProgramArguments": [str(executable), "runner", "run"],
              "EnvironmentVariables": env, "RunAtLoad": True, "KeepAlive": True,
              "StandardErrorPath": str(log), "StandardOutPath": str(log)}
    if cwd:
        result["WorkingDirectory"] = cwd
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agents", type=Path, default=Path.home() / "Library/LaunchAgents")
    parser.add_argument("--ta", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True, help="new staging file; never loaded by this command")
    args = parser.parse_args()
    contents = plistlib.dumps(definition(args.agents, args.ta))
    with os.fdopen(os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as output:
        output.write(contents)
    print(f"Staged {args.output}")


if __name__ == "__main__":
    main()
