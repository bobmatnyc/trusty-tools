Changed

- An ask turn whose origin this build does not know now runs with read tools
  only, whatever the instance's `[grants]` say
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). Before,
  it kept every tool. It loses `own_calendar`, `own_tasks`, `save_markdown`,
  `send_email`, `propose_handoff` and `web_search`, and its system prompt no
  longer offers them.
