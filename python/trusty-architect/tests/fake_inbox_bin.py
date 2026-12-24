#!/usr/bin/env python3
"""Test stand-in for trusty-architect-inbox (#13477).

Why: pm-notify.sh execs the Rust binary from PATH, and this suite runs with no Rust build. conftest.py puts
this file first on PATH as `trusty-architect-inbox`, so the pm-notify.sh tests still check the shim (argv, exit code, inbox default)
over the bundled pm_intake.py, whose output the binary matches on recorded goldens (#13477).
What: execs `python3 <scripts>/pm_intake.py ARGV`, with the binary's verb `pm-notify` given as `notify`.
Test: tests/test_pm_intake.py
"""
import os
import sys

HERE = os.path.dirname(os.path.realpath(__file__))  # reached through a symlink on PATH
SCRIPTS = os.path.join(os.path.dirname(HERE), "scripts")
if not os.path.exists(os.path.join(SCRIPTS, "pm_intake.py")):
    SCRIPTS = HERE  # prototype layout: tests beside the scripts
argv = sys.argv[1:]
if argv[:1] == ["pm-notify"]:
    argv = ["notify"] + argv[1:]
os.execv(sys.executable, [sys.executable, os.path.join(SCRIPTS, "pm_intake.py"), *argv])
