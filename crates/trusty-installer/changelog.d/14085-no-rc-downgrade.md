Fixed

- `tctl install`, `tctl upgrade` and `tctl self-update` no longer replace the installer with an older release (#14085). They now read both `trusty-installer` and `tctl`, plus the running version, and place nothing below the newest of them. A release candidate only at `tctl` used to be replaced by the newest stable release.
  - A `tctl` or `trusty-installer` whose version cannot be read stops the replacement with an error.
  - When GitHub is unreachable, the `cargo install` fallback runs only after crates.io names a version at or above that floor, and installs exactly that version. If cargo cannot provide it, the installed files stay as they are; any other version found afterwards is an error.
  - A failed archive install that already replaced one of the two names no longer lets the `cargo install` fallback place an older release over it.
  - A newer or unreadable installer that lands while another run downloads or builds now stays: the destination is read again right before the write, and that run ends with an error.
  - `tctl install` now prints which older release it refused, and any older build still at the other name.
  - `tctl upgrade` and `tctl upgrade --check` now print why an older installer release is not offered.
