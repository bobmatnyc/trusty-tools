"""Replay driver for task_tag.py (#12471 item e): the script's command line, on the working directory.

Why: the script reads `local/task-mode` beside its own checkout and appends compliance misses to the inbox, both
outside a recording sandbox; the port reads the mode from the checkout and writes misses to the trial store
(`local/cache/shadow`, #12293). This file is copied beside the frozen module at record time; it points ROOT at the
working directory (the sandbox root) and the inbox at the trial store, then runs main() unchanged.
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port task_tag`.
Usage: driver.py <task_tag.py arguments>
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import task_tag as tt  # noqa: E402

tt.ROOT = os.getcwd()
tt.inbox = lambda: os.path.join("local", "cache", "shadow")
sys.argv[0] = "task_tag.py"
sys.exit(tt.main())
