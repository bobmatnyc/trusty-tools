Changed
- The release workflow builds `trusty-summarizer` for macOS arm64 and Linux x86_64/arm64 and attaches the archives to its `trusty-summarizer-v<version>` release; the crate no longer sets `publish = false`. The PDF and Office converter worker is not in the archive ([#12262](https://github.com/bobmatnyc/trusty-tools/issues/12262)).
