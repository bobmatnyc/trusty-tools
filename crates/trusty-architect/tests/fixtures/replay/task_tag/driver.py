"""Replay driver for task_tag.py (#12471 item e): the script's command line, on the working directory.

Why: the script reads `local/task-mode` beside its own checkout and appends compliance misses to the inbox, both
outside a recording sandbox; the port reads the mode from the checkout and writes misses to the trial store
(`local/cache/shadow`, #12293). The frozen script names one person in its voice-relay marker (`VOICE_RE`); the port
reads that name from the Architect config's `owner_name` (an unset name marks no relay as voice).
What: copied beside the frozen modules at record time; it points ROOT at the working directory (the sandbox root) and
the inbox at the trial store, and for `relay-check` builds `VOICE_RE` from `architect_config.load(ROOT).owner_name`
(the recordings seed a synthetic name), then runs main() unchanged. A config that does not load prints
`task_tag: architect_config: <message>` (exit 1), as the port does; no recording reaches it.
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port task_tag`.
Usage: driver.py <task_tag.py arguments>
"""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import architect_config as ac  # noqa: E402
import task_tag as tt  # noqa: E402

tt.ROOT = os.getcwd()
tt.inbox = lambda: os.path.join("local", "cache", "shadow")
if sys.argv[1:2] == ["relay-check"]:
    try:
        owner = ac.load(tt.ROOT).owner_name
    except ac.ConfigError as e:
        print(f"task_tag: architect_config: {e}", file=sys.stderr)
        sys.exit(1)
    tt.VOICE_RE = re.compile(r"\[" + re.escape(owner) + " via Codex") if owner else re.compile(r"(?!)")
sys.argv[0] = "task_tag.py"
sys.exit(tt.main())
