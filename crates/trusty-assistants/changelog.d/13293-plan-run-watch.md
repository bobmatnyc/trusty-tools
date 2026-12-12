Changed
- `ta plan run` waits on a file watch of the assistants root and wakes only when a `plans.jsonl` changes, a new store directory appears, or a plan is due; the 30 s rescan is gone, so an idle runner does no work. A new store directory also gets one catch-up pass 2 s later, and a watch error re-arms the watch with a backoff and runs one catch-up pass (#13293).
