Fixed

- tctl reads a downloaded Linux binary's highest `GLIBC_x.y` need and refuses to install it when the host glibc is older, naming the crate, both versions and `cargo install <crate> --locked` as the source build. trusty-memory and trusty-summarizer previously installed on glibc 2.36 and then failed the health gate (#13712).
