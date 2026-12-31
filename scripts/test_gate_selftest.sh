#!/usr/bin/env bash
#
# test_gate_selftest.sh: fixtures for the test gate, scripts/test_gate.py (#14204).
#
# Why: a gate that accepts a missing, stale or red result still prints a green
#   verdict, so every arm that refuses must be shown to refuse.
# What: runs scripts/tests/test_gate_cases.py. It builds one scratch workspace,
#   runs the plan and verify cases in parallel, then disables one arm of the gate
#   at a time and requires the named case to fail.
# Usage: bash scripts/test_gate_selftest.sh
# Exit: 0 when every case passes and every disabled arm is noticed; 1 otherwise.
# Test: this IS the test. CI runs it in ci.yml beside the selector selftests.

set -euo pipefail

exec python3 "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/tests/test_gate_cases.py"
