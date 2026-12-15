Added
- `mcp::cli::run_process(clock, nonce)`: the `trusty-architect-mcp` process wiring with the clock and nonce passed in; the binary passes the system clock and `/dev/urandom`, and the `replay_mcp_process` example replays all 53 architect-mcp recordings through it on the recorded clock (#13503).
