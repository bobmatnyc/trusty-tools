Fixed

- `tm doctor` no longer stalls for over a minute on a shared cargo target directory that holds one huge directory: the `rust_build_env` size walk now honours its 2-second budget inside a single directory's listing and runs off the doctor's async thread, so it reports an "at least" size and the other rows' time bounds still fire (#12218).
