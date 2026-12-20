Security
- A sandboxed TUI `/launch` and `tm validate --repair` now deploy agents and skills under `<sandbox>/home`, the home `sandbox_launch_home` names, instead of the caller's real home, so the live `~/.trusty-tools/trusty-mpm/claude-config/{agents,skills}` is left unchanged. With `TRUSTY_SANDBOX=1` and no sandbox dir both refuse (#13351).
