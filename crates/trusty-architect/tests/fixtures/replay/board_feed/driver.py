"""Replay driver for board_feed.py (#12299 W4b slice 5): the script's command line, on the working directory.

Why: the script names one installation's boards in its `BOARDS` table and writes its state and the dashboard store
beside its own checkout; the port reads the boards from the rig table's `boards` key and writes only to the trial
store `local/cache/shadow` (#12292 item 3, #12277).
What: copied beside the frozen modules at record time; it sets `run`'s default boards to the `boards` list of
`local/rig.json` in the working directory (the sandbox root; none when the file is absent), and the default
`--state` and `--store-root` to the trial store, as the port's defaults are. Then it runs main() unchanged. Every
`gh` call reaches the recording's fake.
With TRUSTY_ARCHITECT_FEEDS_LIVE=1 (#14224, the port's live mode) the defaults are the script's own places under the
checkout: `inbox/board-feed-state.json` and `local/owner-queue`. The cooldown stamp is read from the sandbox inbox.
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port board_feed`.
Usage: driver.py <board_feed.py arguments>
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import board_feed as bf  # noqa: E402
import dashboard_store as ds  # noqa: E402

ROOT = os.getcwd()
SHADOW = os.path.join(ROOT, "local", "cache", "shadow")
try:
    with open(os.path.join(ROOT, "local", "rig.json"), encoding="utf-8") as f:
        BOARDS = tuple(json.load(f).get("boards", []))
except FileNotFoundError:
    BOARDS = ()
code = bf.run.__code__
names = code.co_varnames[:code.co_argcount]
defaults = list(bf.run.__defaults__)
defaults[names.index("boards") - (len(names) - len(defaults))] = BOARDS
bf.run.__defaults__ = tuple(defaults)
LIVE = os.environ.get("TRUSTY_ARCHITECT_FEEDS_LIVE") == "1"
bf.STATE_PATH = os.path.join(os.path.join(ROOT, "inbox") if LIVE else SHADOW, "board-feed-state.json")
ds.DEFAULT_ROOT = os.path.join(ROOT, "local", "owner-queue") if LIVE else os.path.join(SHADOW, "owner-queue")
if hasattr(bf, "gh_limit"):       # absent at the 13d3208646 freeze
    bf.gh_limit.ROOT = ROOT
sys.argv[0] = "board_feed.py"
sys.exit(bf.main())
