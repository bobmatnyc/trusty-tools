Fixed

- The assistant turn history route keeps `ask-turns.jsonl` lines that carry
  the new `origin` field `ta` records
  ([#13138](https://github.com/bobmatnyc/trusty-tools/issues/13138)). Without
  this, the console would skip every new line as having an unknown field. The
  route does not serve that value: a log turn still has no `origin`, which
  stays `"scheduled"` for a finished scheduled run only (#13112).
