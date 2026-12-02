Fixed
- `tctl install` creates or tightens the data directory of each socket daemon (trusty-memory, trusty-search, trusty-analyze, trusty-mpm, trusty-events) at 0700 regardless of umask, and fails the install if it cannot; under umask 0002 the dirs were 0775 and every dial refused them (#12487)
