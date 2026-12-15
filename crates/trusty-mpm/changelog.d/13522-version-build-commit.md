Fixed
- `tm --version` and `trusty-mpm --version` print the 12-digit build commit after the version, for example `trusty-mpm 1.16.2 (67a884f16116)`, so an installed build can be matched to a commit. A git checkout or a `cargo install --git` build reads it from git; a crates.io build reads it from the packaged `.cargo_vcs_info.json`; a build with neither prints the bare version (#13522).
