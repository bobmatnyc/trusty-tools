Fixed
- `ta tui` sends the owner token (`X-TA-Owner-Token`) on every write to ta-chat, read from `$TA_OWNER_TOKEN_FILE` or the mobile gateway's `owner-token` file; a missing or group/other-readable file fails the write with "owner token unavailable" and sends nothing (#13159).
