Fixed

- On macOS, eviction now asks the allocator to return freed pages at once (`malloc_zone_pressure_relief`); before, it waited 30-100 s for the allocator's own schedule. The idle-eviction log no longer reports an `rss_after_mb` read before the pages came back, which always equalled `rss_before_mb`; a separate line reports `rss_settled_mb` 100 s after the purge ([#14094](https://github.com/bobmatnyc/trusty-tools/issues/14094))
