"""Per-installation reverse-domain prefixes for the native app tools (#13125).

A prefix resolves, first match wins, from the environment variable of the same
name, the untracked Config/Local.xcconfig, then the neutral default in the
committed Config/Shared.xcconfig. Xcode reads the same two files, so a tool and
the built app agree. `python3 -I local_ids.py <KEY>` prints one prefix.
"""
import os
import re
import sys
from pathlib import Path

CONFIG = Path(__file__).resolve().parents[1] / "Config"
KEYS = ("TA_APP_ID_PREFIX", "TA_SERVICE_ID_PREFIX")
ASSIGNMENT = re.compile(r"^\s*([A-Z_][A-Z0-9_]*)\s*=\s*(\S+)\s*(?://.*)?$")


def settings(path):
    """Plain `KEY = value` assignments of one xcconfig file; none when it is absent."""
    if not path.is_file():
        return {}
    return {match[1]: match[2] for match in map(ASSIGNMENT.match, path.read_text().splitlines()) if match}


def prefix(key, config=CONFIG, environ=os.environ):
    if key not in KEYS:
        raise KeyError(key)
    value = (environ.get(key) or settings(config / "Local.xcconfig").get(key)
             or settings(config / "Shared.xcconfig").get(key))
    if not value:
        raise SystemExit(f"{key} is not set in {config / 'Shared.xcconfig'}.")
    return value


if __name__ == "__main__":
    print(prefix(sys.argv[1]))
