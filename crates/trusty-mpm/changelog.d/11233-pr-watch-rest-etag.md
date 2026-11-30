Fixed

- The daemon's PR watch no longer spends the GraphQL quota. Each poll used `gh pr view`, a GraphQL query, for every watched PR every minute, which drained the 5000-point hourly quota within minutes of its reset. It now reads the pull, its head's check runs and its combined commit status through the REST API, with the same state, head, base and checks as before (#11233).
- Those REST reads are conditional: the watch keeps each reply's `ETag` and sends `If-None-Match`, and a `304 Not Modified` reuses the cached reply and costs no quota. A 304, a REST error, a rate-limit refusal or an unparsable reply never reads as a closed PR and never drops the watch (#11233).
- A watched PR whose reads all answer 304 is polled less often: after the first unchanged poll it waits 120 seconds, then 240 seconds (the cap), at the default interval. Any change puts it back on every tick (#11233).
