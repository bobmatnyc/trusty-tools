Fixed

- A clean exit of the embedder sidecar (for example a SIGTERM to the python child) no longer leaves embedding unhealthy: the supervisor restarts it, and repeated clean exits exhaust `TRUSTY_EMBEDDERD_MAX_RESTARTS` and trigger the ort fallback and python re-arm, as crashes do (#13576).
