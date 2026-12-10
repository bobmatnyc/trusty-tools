Fixed

- `tctl install` on macOS prints at most one Full Disk Access line: FDA is needed only for trusty-search index roots on external or network volumes, with a pointer to the release-workflow FDA section. It no longer prints grant or remove/re-add steps, on a fresh install or a reinstall. `install.sh` drops its unconditional FDA box for one conditional sentence, and its FDA link now targets that section (#12587).
