Added

- `ask::availability::free_slots` computes a window's free slots from calendar listings, keeping a buffer before and after each event, counting expanded recurring instances, and reporting a failed, partial or unexpanded calendar as missing instead of free; `check_candidate` checks a drafted slot against that result ([#13773](https://github.com/bobmatnyc/trusty-tools/issues/13773))
