Changed

- `reqwest` is now optional, behind a new `daemon-bridge` feature that is on by default and compiles `daemon_bridge` and `single_flight`. A consumer that needs only the JSON-RPC wire types sets `default-features = false` and links no HTTP client. Default-featured consumers see no change (#13964)
