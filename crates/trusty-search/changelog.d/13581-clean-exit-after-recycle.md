Fixed

- A clean exit of the embedder sidecar during a recycle no longer leaves embedding down with no signal: the supervisor restarts it, and when `TRUSTY_EMBEDDERD_MAX_RESTARTS` runs out the ort fallback starts, as after a crash (#13581).
