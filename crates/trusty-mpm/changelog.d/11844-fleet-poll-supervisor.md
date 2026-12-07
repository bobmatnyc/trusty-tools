Fixed
- The Architect's `scripts/start-fleet-poll.sh` now runs `poll-supervise.sh` as the poller session command, so a fresh `tm fleet init` install restarts a hung or exited `fleet-poll.py` (#11844).
