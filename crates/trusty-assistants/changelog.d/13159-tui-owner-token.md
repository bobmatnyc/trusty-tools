Fixed
- `ta tui` sends the owner token (`X-TA-Owner-Token`) on every write to ta-chat, read from `$TA_OWNER_TOKEN_FILE` or the mobile gateway's `owner-token` file; a missing or group/other-readable file fails the write with "owner token unavailable" and sends nothing (#13159).
- `ta tui` sends the owner token only to an `https` URL or a loopback host (`localhost`, 127.0.0.0/8, `::1`); a write to plain http on any other host fails with "owner token unavailable" and sends nothing. `ta tui` follows no redirect, so the token never goes to a second host (#13159).
- ta-chat now refuses every write that has no `Origin` and no valid owner token with 403 `owner_required` (#13159).
- A phone gateway with no owner-token file, or one with group or other permission bits, gets 403 on every phone write. This fail-closed behaviour is intentional: provision the gateway's owner-token file with mode 0600 before upgrading (#13159).
