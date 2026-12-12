Added

- `worker::locate_worker_from` takes the executable's directory so a test can exercise the beside-the-executable lookup under any Cargo build-dir layout; `locate_worker` behaves as before (#13001)
