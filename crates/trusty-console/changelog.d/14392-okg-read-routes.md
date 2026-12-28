Added

- `POST /api/console/assistants/{id}/okg/<read>` reads one assistant's knowledge tree: `types`, `list`, `suggest`, `search`, `neighbours` and `show`. The owner rule of the configuration routes applies, nothing is written, and no query, title or entry id is logged. A newer typeahead stops the older one ([#14392](https://github.com/bobmatnyc/trusty-tools/issues/14392)).
- These routes need a `ta` with the `ta okg` read commands; an older one is reported as `ta_outdated`.
