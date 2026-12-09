Fixed

- `get_train_schedule` returns a trip for a `from` → `to` ask only when the
  train reaches `to` after `from`
  ([#12981](https://github.com/bobmatnyc/trusty-tools/issues/12981)). The
  live Metro-North feed omits `stop_sequence`, and an absent sequence used to
  count as "in order", so an inbound train's terminal arrival at Grand Central
  was listed as a departure toward Stamford, arriving before it left. When
  either stop has no `stop_sequence`, the stop's position in the trip's list
  now decides the travel order.
- The ask prompt tells every assistant that when a request needs a dedicated
  tool it does not have (for example live train times), it says plainly "I
  have no tool for that" before offering alternatives, and that a web search
  is not a substitute for live data
  ([#12981](https://github.com/bobmatnyc/trusty-tools/issues/12981)). The
  rule sits before any skill's instructions, so an assistant holding the
  Metro-North skill still calls its train tools.
