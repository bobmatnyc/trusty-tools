Fixed

- The embedder supervisor now restarts a sidecar that exits with status 0 while its recycle replacement is starting, under the same back-off and `max_restarts` as a crash; when the restarts run out it sets `terminated` and `has_given_up`. Before, supervision stopped with no signal (#13581).
