Fixed
- `tctl upgrade --check` (and `tctl updates`) no longer reports "All stable-set tools are up to date." when crates.io lookups fail: it names each tool it could not check and exits 1 (#12474)
- `tctl upgrade` without `--check` no longer reports "up to date" when crates.io lookups fail: it lists the updates it found and the tools it could not check, applies nothing, and exits 1 (#12474)
