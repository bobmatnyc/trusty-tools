Fixed
- The `trusty-memory` daemon runtime now runs at most 64 blocking-pool threads instead of tokio's default of 512; further blocking work queues. A burst of redb reads and writes, or writes stuck behind an unfinished transaction (#8314), no longer starts hundreds of threads (#12757).
