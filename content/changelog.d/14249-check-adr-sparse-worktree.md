Fixed

- The `tm-adr` skill's `check_adr.sh` 1.1.0 refuses a worktree that sparse checkout left incomplete, when the repository tracks `lib/require_full.sh` beside the script. Without that file it runs as before ([#14249](https://github.com/bobmatnyc/trusty-tools/issues/14249)).
