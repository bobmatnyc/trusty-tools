Fixed

- An embedder init that outlasts the startup deadline (`TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS`, 60 s by default), such as a first python venv bootstrap, now installs the embedder when it finishes, with no daemon restart. Until then `/health` reports that the init is still running; an init that fails still reports its own error ([#13800](https://github.com/bobmatnyc/trusty-tools/issues/13800))
