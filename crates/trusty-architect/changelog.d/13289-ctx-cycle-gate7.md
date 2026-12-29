Fixed

- `trusty-architect-session ctx-cycle` gate 7 (rate limit) counts every live cycle that reached the `/clear` step, whatever its exit code. A cycle that kept failing after `/clear` was not counted, so it never reached the hourly or daily limit. A live cycle that crashes from that step on, for example on an unwritable `ctx-cycle.log`, now leaves its row with exit 1, so it is counted too. The frozen `ctx-cycle.py` still counts only exit 0; the README records the difference (#13289).
