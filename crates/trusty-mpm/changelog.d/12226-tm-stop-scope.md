Fixed
- `tm stop` and `tm restart` stop only the daemon listening on the current environment's socket, so a stop run under a sandbox env no longer stops the host daemon (#12226). With no daemon on that socket, `tm stop` stops nothing, names the socket, and exits non-zero; a daemon that survives SIGKILL is now an error too.
- `tm stop` removes the autostart pidfile only when it names the daemon it stopped (#12226).
