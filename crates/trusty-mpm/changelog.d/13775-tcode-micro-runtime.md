Added

- The runtime value `tcode-micro` starts a managed session with `tcode run-task … --mode micro` ([#13775](https://github.com/bobmatnyc/trusty-tools/issues/13775)). It is opt-in and not advertised as a default: the default stays `claude-code`, and `tcode` launches as before.
  - The launch is refused unless `tcode run-task --help` lists `micro`; install a `tcode` with micro mode.
  - An older `tm` (v2.0.0-rc.2) still loads the session store, and reads a `tcode-micro` session as a normal `tcode` one. With auto-resume on, it relaunches a finished micro session once, in normal mode, with the full tool set and no sandbox. Before a downgrade, turn auto-resume off or decommission the micro sessions.
  - A `tcode-micro` request is refused, naming the session, when the project's live session runs another runtime. It reconnects only to a live `tcode-micro` session.
  - A `tcode-micro` session is not marked `errored` because no `claude` process is in the pane. `tm` does not observe whether it started.
  - A stopped `tcode-micro` session is never resumed automatically, because a finished run also reads as stopped. `tm session resume` still starts it.
