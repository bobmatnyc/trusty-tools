Fixed

- `TRUSTY_VERSION=<version> sh install.sh` now passes the pinned version, with any `trusty-installer-v` or `v` prefix stripped, to `trusty-installer install`. The installer then keeps itself at that version instead of resolving trusty-installer to the newest stable release. Before, a prerelease pin such as `0.19.0-rc.2` made the install step target `0.18.0`, refuse the downgrade, and exit 2 (#14016).
- `tctl install` run by an installer newer than every stable release keeps the running installer when the build at the install destination is that same version, instead of refusing the older release and exiting 2. Every other member, and a newer build at the destination that is not the running installer, is still refused (#14016).
- On a host without launchd, the verify step shows a daemon that only launchd starts as `skipped (not applicable on Linux: launchd is macOS-only)` instead of `down (...)`. In `--json`, that row's `health` is `"skipped"`, not `"down"` (#14016).
