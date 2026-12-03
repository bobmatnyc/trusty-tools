Changed
- The bundled `il-archive.py` takes its `dashboard retire --keep-free` default from `dashboard_derive.SPACE // 4`, a quarter of the id space, as the Rust port does (#12433). Its `dashboard_derive` is still the hex scheme, so the value stays 64; provenance and seed history record the new bytes.
