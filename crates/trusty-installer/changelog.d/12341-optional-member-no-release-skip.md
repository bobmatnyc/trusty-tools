Fixed
- `tctl install` skips an optional member that has no release archive and no crates.io crate even when its binary is already installed, and exits 0; a required member in that state still fails the install ([#12341](https://github.com/bobmatnyc/trusty-tools/issues/12341)).
