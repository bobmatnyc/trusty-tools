Fixed

- `tctl install trusty-memory` and `tctl install trusty-summarizer` on a Linux host below glibc 2.39 (Debian 12, Ubuntu 22.04, Amazon Linux 2023) now download the `x86_64-linux-al2023` / `aarch64-linux-al2023` load-dynamic asset and print the `ORT_DYLIB_PATH` setup note, as `trusty-search` already did. Before, they got the native asset, which fails with `GLIBC_2.38 not found` (#13712).
