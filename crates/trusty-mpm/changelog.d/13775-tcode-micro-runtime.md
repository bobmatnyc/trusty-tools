Added

- The runtime value `tcode-micro` starts a managed session with `tcode run-task … --mode micro` ([#13775](https://github.com/bobmatnyc/trusty-tools/issues/13775)). It is opt-in and not advertised as a default: the default stays `claude-code`, and `tcode` launches as before.
  - The launch is refused unless `tcode run-task --help` lists `micro`; install a `tcode` with micro mode.
  - An older `tm` still loads the session store. If it resumes a `tcode-micro` session, or writes the store, that session becomes a normal `tcode` one. It then runs with the normal tool set and is no longer limited to the one sandboxed tool.
  - A `tcode-micro` request is refused, naming the session, when the project's live session runs another runtime. It reconnects only to a live `tcode-micro` session.
  - `tcode` and `tcode-micro` sessions are no longer marked `errored` because no `claude` process is in the pane. `tm` does not observe whether they started.
  - A stopped `tcode-micro` session is never resumed automatically, because a finished run also reads as stopped. `tm session resume` still starts it.
  - A stopped `tcode` session is still resumed automatically when auto-resume is on. The resume no longer ends in `errored`, so a finished task can run again, more than once.
