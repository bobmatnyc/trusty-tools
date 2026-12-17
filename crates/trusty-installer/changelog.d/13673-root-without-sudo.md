Fixed

- `tctl install` no longer prefixes the Linux tmux auto-install with `sudo` when it runs as root, so a root shell with no `sudo` binary (for example `debian:stable`) installs tmux instead of failing with `sudo: not found`. When it is neither root nor has `sudo` on PATH, it runs nothing and says that root is needed and which command to run as root (#13673).
