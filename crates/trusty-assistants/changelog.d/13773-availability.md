Added

- `calendar_availability`, a read-only ask tool registered for every instance with no `[grants]` row, returns a window's free slots across the own and owner calendars, keeping a buffer before and after each event (never at the window's edges), counting expanded recurring instances, and reporting a failed, partial or unexpanded calendar as missing instead of free; `ask::availability::check_candidate` checks a drafted slot against that result ([#13773](https://github.com/bobmatnyc/trusty-tools/issues/13773))
