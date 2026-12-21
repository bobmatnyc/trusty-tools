Fixed
- A session registered by its `SessionStart` hook now records the hook's working folder, and a newer session of the same `claude` marks the earlier ones Stopped and superseded, keeping them. `tm status` prints how many sessions are live and how many were superseded (#13910).
