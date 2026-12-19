Added

- The runtime value `tcode-micro` starts a managed session with `tcode run-task … --mode micro` ([#13775](https://github.com/bobmatnyc/trusty-tools/issues/13775)). It is opt-in and not advertised as a default: the default stays `claude-code`, and `tcode` launches as before.
  - The launch is refused unless `tcode run-task --help` lists `micro`; install a `tcode` with micro mode.
  - An older `tm` still loads the session store. If it resumes a `tcode-micro` session, or writes the store, that session becomes a normal `tcode` one. It then runs with the normal tool set and is no longer limited to the one sandboxed tool.
