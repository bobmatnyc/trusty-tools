Fixed
- A Keychain read that raises a prompt nobody answers no longer hangs the broker sockets: the read fails with a named `KeychainTimeout` error after 10 s, a second read while it is still blocked fails at once with `KeychainBusy`, and the socket answers its usual error (#12110)
