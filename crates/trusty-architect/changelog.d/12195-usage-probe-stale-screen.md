Fixed
- `trusty-architect-usage-probe` no longer records an earlier `/usage` screen that is still in the pane's scrollback. It reads only the capture lines below the capture taken before the send, so a probe with no new screen records nothing and exits 1, and a new screen is recorded with its own figures. The prototype's `usage-probe.sh` is not changed yet. (#12195)
