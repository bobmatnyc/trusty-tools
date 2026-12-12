Changed
- `ta plan run` waits on a file watch of the assistants root and wakes at once when a `plans.jsonl` changes or a new store directory appears, or when a plan is due; the 30 s rescan is gone. One safety check re-reads the stores every ten minutes in case a change event is missed, and re-arms a watch that failed (#13293).
