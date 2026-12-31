Added

- The runtime value `tcode-micro` starts a managed session with `tcode run-task … --mode micro` ([#13775](https://github.com/bobmatnyc/trusty-tools/issues/13775)). It is opt-in and not advertised as a default: the default stays `claude-code`, and `tcode` launches as before.
  - The launch is refused unless `tcode run-task --help` lists `micro`; install a `tcode` with micro mode.
  - An older `tm` (v2.0.0-rc.2) still loads the session store, and reads a `tcode-micro` session as a normal `tcode` one. With auto-resume on, it relaunches a finished micro session once per daemon start, in normal mode, with the full tool set and no sandbox. Before a downgrade, turn auto-resume off or decommission the micro sessions.
  - A `tcode-micro` request is one-shot. It never reconnects to a live session, micro or not, and always starts a new one, also over MCP `session_new` and SM-STDIO, which always send `force_new: false`. A finished micro session is marked `Stopped` by the runtime reaper.
  - A `tcode-micro` session is always ephemeral, even when the request sends `ephemeral: false`. The 24 h ephemeral reap tears a finished micro session down on both launch sites. On the main checkout it ends the tmux session and leaves the checkout, also when the checkout is dirty or an active session works in it. On a worktree launch it also removes the worktree.
  - The reap keeps a worktree micro session whose worktree holds unsaved work, for an operator.
  - Only micro sessions skip those reap checks. Any other ephemeral session on the main checkout is kept, as before, when the checkout is dirty or an active session works in it.
  - `tm session decommission-ephemeral` also selects micro sessions, and spares a micro run that is still in progress. Workspace data is still protected: it never deletes a main checkout or a worktree with unsaved work.
  - The `tcode run-task --help` probe of a micro launch runs off the daemon's async workers.
  - A `tcode-micro` session is not marked `errored` because no `claude` process is in the pane. `tm` does not observe whether it started.
  - A stopped `tcode-micro` session is never resumed automatically, because a finished run also reads as stopped. `tm session resume` still starts it.
