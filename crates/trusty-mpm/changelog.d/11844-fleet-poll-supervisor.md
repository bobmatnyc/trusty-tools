Fixed
- The Architect's `scripts/start-fleet-poll.sh` now runs `poll-supervise.sh` as the poller session command, so a fresh `tm fleet init` install restarts a hung or exited `fleet-poll.py` (#11844).
- A changed `scripts/poll-supervise.sh` now restarts a running poller once on `tm architect up` or `restart`, like the other poller scripts (#11844).
