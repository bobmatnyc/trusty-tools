Fixed

- `get_train_schedule` returns a trip for a `from` → `to` ask only when the
  train reaches `to` after `from`
  ([#12981](https://github.com/bobmatnyc/trusty-tools/issues/12981)). The
  live Metro-North feed omits `stop_sequence`, and an absent sequence used to
  count as "in order", so an inbound train's terminal arrival at Grand Central
  was listed as a departure toward Stamford, arriving before it left. When
  either stop has no `stop_sequence`, the stop's position in the trip's list
  now decides the travel order.
