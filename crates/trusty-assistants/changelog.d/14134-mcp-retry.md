Fixed

- An ask daemon retries, on a later ask, an MCP server that did not finish its
  handshake at startup
  ([#14134](https://github.com/bobmatnyc/trusty-tools/issues/14134)). At login
  trusty-memory could miss the 10 s bound, and the daemon then ran without
  memory tools until a restart. A server that failed is tried again after
  30 s, the wait doubling to 10 min after each failure; one retry runs at a
  time, and the servers that connected keep their sessions.
  A trusty-search retried on a different `--index` than the one first read
  refuses every search rather than keep the old index.
