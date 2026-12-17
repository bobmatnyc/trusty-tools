Fixed
- The IL `datg` default now names the program (`trusty-architect-il datg ...`) when `DATG_CMD` is unset, instead of failing with the il usage line: in `architect_status`'s IL digest, in `trusty-architect-il-jobs` `il-cron` and `hydrate`, in the poller's il-cron step, and in `trusty-architect-session` `init` and `doctor` (whose "IL acts readable" check failed by default) (#13693).
