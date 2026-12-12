Fixed

- `ta ask` keeps a save's reply when the same turn's knowledge-base search for a named source failed or found nothing. A build request ("make the Q4 brief …") whose `save_markdown` call saved or was refused as a duplicate keeps the outcome and the file path, and the search outcome is added as a note. A build request with no save call still gets the not-found or search-failed reply ([#13345](https://github.com/bobmatnyc/trusty-tools/issues/13345)).
