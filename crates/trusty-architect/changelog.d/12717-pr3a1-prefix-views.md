Added

- Dashboard: `Dashboard::with_prefix(Prefix)` serves the page and the Live page under a mount prefix; it rewrites absolute page paths and inserts a shim that maps fetch, XHR, `EventSource`, `window.open` and URL setters to the mount. Unset, the served bytes are unchanged (#12717).
- Dashboard: `GET /api/projects/key-names` (names only, child stdin closed, 30 s bound) and `GET /api/cli-profiles` are served by `LiveViews`; `/config.json` carries `features` (`secrets` off, `cli_profiles` on, `project_lifecycle` off) when the views report them (#12717).
- Dashboard: `live_views::tailnet::names` looks up this host's MagicDNS name for the tailnet `Origin` guard (#12717).
