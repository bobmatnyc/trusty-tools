#!/usr/bin/env bash
#
# sandbox_browser_daemon_selftest.sh — checks for scripts/sandbox_browser_daemon.sh (#14102).
#
# Why: the launcher's isolation, its refusals and its proof that the pid is gone must be shown, not assumed.
# What: runs crates/trusty-browser/tests/live/test_browser_launcher.py, which drives the launcher with a stand-in
#   program: the environment is built new, an unsafe folder, home or build is refused, and every stop ends the pid.
#   No real broker, no browser, no Keychain, no build. Needs python3 with pytest.
# Usage: scripts/sandbox_browser_daemon_selftest.sh [pytest options]
# Portability: bash 3.2; macOS, since a refusal is tested with ~/Library.
if [ -z "${BASH_VERSION:-}" ]; then exec bash "$0" "$@"; fi
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
python3 -c 'import pytest' 2>/dev/null || { echo "sandbox_browser_daemon_selftest: python3 has no pytest" >&2; exit 1; }
exec env PYTHONDONTWRITEBYTECODE=1 python3 -m pytest -q -p no:cacheprovider \
  crates/trusty-browser/tests/live/test_browser_launcher.py "$@"
