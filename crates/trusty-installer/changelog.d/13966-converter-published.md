Documentation

- The companion-binary docs no longer call `trusty-summarizer-convert` `publish = false`: it is its own published crate, which `cargo install trusty-summarizer` still does not build. The release.yml drift test now also pins the summarizer build's `CARGO_FEATURES` to `trusty-summarizer-convert/summarizer-backends` (#13966)
