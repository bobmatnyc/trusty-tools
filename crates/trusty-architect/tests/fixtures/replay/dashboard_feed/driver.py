"""Replay driver for dashboard_feed.py (#12299 W4b slice 5): the script's command line, on the working directory.

Why: the script reads the token watcher's files beside its own checkout and writes the feed, the usage ledger's
accounts and the dashboard store there, outside a recording sandbox; the port reads the checkout's files and writes
only to the trial store `local/cache/shadow` (#12292 item 3).
What: copied beside the frozen modules at record time; it points the checkout at the working directory (the sandbox
root): the hourly rollup `local/usage/token-hourly.jsonl`, the watcher state `<SUPERVISOR_INBOX_DIR or inbox>/
token-watch-state.json` and the ledger `local/usage/ledger.jsonl`; the default `--out` and `--store-root` at the
trial store, as the port's defaults are. Then it runs main() unchanged. A traceback is printed as its last line,
`dashboard_feed: <type>: <message>` (exit 1), as the port prints it.
With TRUSTY_ARCHITECT_FEEDS_LIVE=1 (#14224, the port's live mode) the defaults are the script's own places under the
checkout: `<SUPERVISOR_INBOX_DIR or inbox>/dashboard-feed.json` and `local/owner-queue`.
examples/replay_port/tasks_w3d.rs mirrors it as `replay_port dashboard_feed`.
Usage: driver.py <dashboard_feed.py arguments>
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import dashboard_feed as df  # noqa: E402
import dashboard_store as ds  # noqa: E402
import token_watch as tw  # noqa: E402

ROOT = os.getcwd()
SHADOW = os.path.join(ROOT, "local", "cache", "shadow")
tw.HOURLY_PATH = os.path.join(ROOT, "local", "usage", "token-hourly.jsonl")
INBOX = os.environ.get("SUPERVISOR_INBOX_DIR") or os.path.join(ROOT, "inbox")
LIVE = os.environ.get("TRUSTY_ARCHITECT_FEEDS_LIVE") == "1"
tw.STATE_PATH = os.path.join(INBOX, "token-watch-state.json")
df.OUT_PATH = os.path.join(INBOX if LIVE else SHADOW, "dashboard-feed.json")
df.LEDGER = os.path.join(ROOT, "local", "usage", "ledger.jsonl")
ds.DEFAULT_ROOT = os.path.join(ROOT, "local", "owner-queue") if LIVE else os.path.join(SHADOW, "owner-queue")
sys.argv[0] = "dashboard_feed.py"
try:
    code = df.main()
except Exception as e:  # noqa: BLE001 - the script's traceback, as one line
    print(f"dashboard_feed: {type(e).__name__}: {e}", file=sys.stderr)
    code = 1
sys.exit(code)
