"""Replay driver for task_tag.py (#12471 item e): the script's command line, on the working directory.

Why: the script checks for a removed `local/task-mode` beside its own checkout and appends compliance misses to the
inbox, both outside a recording sandbox; the port reads the checkout and writes misses to the trial store
(`local/cache/shadow`, #12293).
What: copied beside the frozen modules at record time; it points ROOT at the working directory (the sandbox root) and
the inbox at the trial store, then runs main() unchanged. #12897: the mode comes from `[pm] task_ref_mode` in
`<HOME>/.trusty-mpm/config.toml` (HOME is the sandbox root), and no text exempts a relay, so the driver no longer
builds a voice marker from `architect_config`.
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
