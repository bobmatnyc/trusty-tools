Fixed

- An embedder init that outlasts the startup deadline (`TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS`, 60 s by default), such as a first python venv bootstrap, now installs the embedder when it finishes, with no daemon restart. Until then `/health` reports the embedder as `initializing` and `POST /indexes` answers the retryable "embedder initializing" 503; only an init that fails reports `error` and the init-failure answer ([#13800](https://github.com/bobmatnyc/trusty-tools/issues/13800))
