Added

- The extension popup shows the build the Chrome profile has loaded (the manifest `version_name`, or `version` when there is none). While connected it also says whether that build is the one the Trusty Browser service expects, naming both builds when they differ; an unknown expected build makes no claim. The worker returns the stamp from its latest handshake in the popup's `status` reply ([#12982](https://github.com/bobmatnyc/trusty-tools/issues/12982))
