Fixed

- The embedder supervisor now treats an unrequested sidecar exit with status 0 as a crash: it restarts the sidecar under the same back-off and `max_restarts` budget, and once that budget is spent it sets `terminated` and `has_given_up` as it does after crashes. Before, a clean exit ended supervision with neither signal set, so trusty-search never fell back to ort and embedding stayed broken until a restart. Explicit shutdown, idle-shutdown and recycle are unchanged (#13576).
