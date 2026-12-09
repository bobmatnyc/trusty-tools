Added
- `poller::auto_sleep`, a port of the Architect's `auto_sleep.py`: once per local date it sets the owner's `user_state` to `sleeping` at the configured `sleep_start`, through the `dashboard_store.py` port with actor `poller`. It replays a golden recorded from the frozen Python in both store formats and is not wired to any entry point yet (#12301).
