Added
- Tests: a regression check for the cold first query. A cold-parked index is loaded from disk by its first search, its vector lane reads the mmap view without promoting it, and the stage and vector-split timings nest inside `latency_ms`; the repeat query takes the warm path ([#12108](https://github.com/bobmatnyc/trusty-tools/issues/12108))
