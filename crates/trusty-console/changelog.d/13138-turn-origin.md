Added

- The assistant turn history route serves each turn's `origin` (`cli`, `mcp`,
  `plan`, `event` or `unknown`) when `ta` recorded one
  ([#13138](https://github.com/bobmatnyc/trusty-tools/issues/13138)). Without
  this, the console would skip every new `ask-turns.jsonl` line as having an
  unknown field; older lines are served unchanged, without `origin`.
