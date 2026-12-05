Fixed
- Every multi-thread tokio test now runs on 2 worker threads instead of one per core, so a parallel test run no longer starts cores² runtime workers and saturates the host. A source-scanning test fails on any new multi-thread test that leaves `worker_threads` unset (#12757).
