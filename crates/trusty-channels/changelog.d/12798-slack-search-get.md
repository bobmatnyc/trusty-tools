Fixed

- `slack_search_messages` now sends `search.messages` as a GET with `query` and `count` in the URL query; Slack ignored the JSON POST body and answered `invalid_arguments` (refs [#12798](https://github.com/bobmatnyc/trusty-tools/issues/12798))
