Fixed

- `launchd_labels` now registers `com.trusty.ta-mac-autobuild` (constant `TA_MAC_AUTOBUILD`, a `SERVICES` row with member `ta-mac-autobuild`), the label of the Mac app autobuild job in `scripts/launchd/com.trusty.ta-mac-autobuild.plist`. The workspace label scan accepted no unregistered label, so it failed on that plist (Refs [#14911](https://github.com/bobmatnyc/trusty-tools/issues/14911))
